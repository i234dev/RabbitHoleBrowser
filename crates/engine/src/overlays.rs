//! "Remove intrusive overlays": what lies over the page and keeps the user
//! from it is hidden, and a page that was kept from scrolling scrolls, at
//! the user's request and until the user takes it back.
//!
//! * What lies over the page is found with hit tests at a grid of points, so
//!   it is what the user sees on top, in whatever shadow tree. The document
//!   is not searched for it, and nothing here runs unless it is asked for
//!   (but for [`Engine::over_page`], a few hit tests at a click).
//! * Nothing is removed or clicked: elements get a [`BrowserMark`], which no
//!   script sees as a change of the tree. A cookie dialog that is hidden has
//!   been neither accepted nor refused.
//! * What cannot be looked at whole, because a frame of another process is in
//!   it or it is too large, is left until the user says to hide it anyway.
//! * A page that stops the finger or the wheel does it on the document. The
//!   listeners there no longer can, but while a finger drags something of the
//!   page's (`Page::dragged_by_page`).
//! * What has a password, a payment or text of the user in it stays, and so
//!   do menus, players, editors, what the user opened and can close, and
//!   what is the page itself.
//! * What came back afterwards, and the sites where the user wants this
//!   always, are in [`standing`]. Without being asked, less is hidden: see
//!   [`By::Site`].

mod selector;
pub(crate) mod standing;

pub use rabbithole_adblock::overlay as rules;
pub use selector::valid_rule;
pub use standing::{Site, Sites};

/// Rules offered for one page at most.
pub const MOST_RULES: usize = 8;

use std::collections::HashMap;

use rabbithole_dom::{BrowserMark, Document, DocumentWeak, NodeId};
use rabbithole_style::{Overflow, PointerEvents, Position};

use crate::consent::{accessible_name, classify_button, contains, is_button_like, is_consent_text, raised, rendered, viewport_rect, visible_text};
use crate::{Engine, Page};

/// The points where the page is asked what is on top.
const COLUMNS: usize = 5;
const ROWS: usize = 7;
const POINTS: usize = COLUMNS * ROWS;
/// A sheet, its backdrop and what they covered are found one after another.
const ROUNDS: usize = 4;
/// Score from which something is hidden (see [`Look::score`]).
const ENOUGH: u32 = 5;
/// The same when nobody asked.
const PLAIN: u32 = 7;
/// Things hidden that are known again when they come back.
const KNOWN: usize = 16;
/// Text read of the page or of one element at most.
const TEXT: usize = 60_000;
/// Elements looked at below one at most; more is too large to be sure of.
const NODES: usize = 20_000;

/// Why something that covers the page was left there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// It asks for a password or a payment.
    SignIn,
    /// The user wrote in it.
    Typed,
    /// The user opened it and can close it.
    Opened,
    /// A frame in it cannot be read from here.
    Frame,
    /// It has too much in it to look at.
    Large,
}

/// What [`Engine::remove_overlays`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Removed {
    /// Elements hidden.
    pub hidden: usize,
    /// The page could not be scrolled and now can.
    pub freed: bool,
    /// One of the elements hidden is a cookie dialog, not answered.
    pub consent: bool,
    /// One of them asks for consent as far as can be told, or nobody could look
    /// at it: it is not to go by itself another time.
    pub once: bool,
    /// Nothing was done because of this.
    pub left: Option<Left>,
    /// Where the page was before it was fixed in place: to scroll to.
    pub scroll_to: Option<f32>,
}

/// Who wants something hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    /// The user, who sees it; `anyway`: also what cannot be looked at.
    User { anyway: bool },
    /// The user did, and here it is again: nothing else goes.
    Again,
    /// The user chose the site. What may be of use stays: a cookie dialog,
    /// anything with a field or a frame in it, what came with a press or had
    /// one in it.
    Site,
}

impl By {
    fn anyway(self) -> bool { self == By::User { anyway: true } }
    fn user(self) -> bool { matches!(self, By::User { .. }) }
}

/// What something that was hidden looks like when it is back.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Known {
    tag: String,
    /// The tree it is in, by the tag of its host.
    host: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    text: String,
}

impl Known {
    fn new(page: &Page, n: NodeId) -> Known {
        let doc = &page.doc;
        let names = |name| doc.attr(n, name).unwrap_or("").split_ascii_whitespace().filter(|c| selector::stable(c)).map(str::to_string).collect::<Vec<_>>();
        Known {
            tag: doc.tag(n).unwrap_or("").to_string(),
            host: doc.containing_shadow_root(n).and_then(|r| doc.shadow_host(r)).and_then(|h| doc.tag(h)).map(str::to_string),
            id: names("id").pop(),
            classes: names("class"),
            text: visible_text(page, n, 200).split_whitespace().collect::<Vec<_>>().join(" "),
        }
    }

    /// Is `self` what `old` was? By what it says or, if it says nothing, by
    /// its names. (The same frame of a dialog may say something else.)
    fn is(&self, old: &Known) -> bool {
        let named = self.id.is_some() && self.id == old.id || !old.classes.is_empty() && self.classes == old.classes;
        self.tag == old.tag && self.host == old.host && if self.text.len() >= 8 { self.text == old.text } else { self.text == old.text && named }
    }
}

/// What was done to a page, to undo it.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// The document the rest is about.
    document: Option<DocumentWeak>,
    marked: Vec<NodeId>,
    /// Those of them no rule is made for (see [`Removed::once`]).
    once: Vec<NodeId>,
    /// The page's own lock on the scroll does not count.
    freed: bool,
    /// Where the page was when it was freed.
    was: Option<(f32, f32)>,
    /// What came over the page in a click of the user.
    opened: Vec<NodeId>,
    /// What was hidden.
    known: Vec<Known>,
    /// The videos were told ([`Engine::tell_videos`]).
    videos_alone: bool,
}

impl Page {
    fn overlays_are_current(&self) -> bool {
        self.overlays.document.as_ref().is_some_and(|d| d.is_for(&self.doc))
    }

    /// Did the user free this document from what locks its scroll?
    pub(crate) fn overlays_freed(&self) -> bool {
        self.overlays.freed && self.overlays_are_current()
    }

    /// The state of the document there is now: `document.open()` begins another.
    fn overlays_state(&mut self) -> &mut State {
        if !self.overlays_are_current() {
            self.overlays = State { document: Some(self.doc.weak_identity()), ..State::default() };
        }
        &mut self.overlays
    }

    /// Was `n` hidden before, or is it like something that was?
    fn was_taken_away(&self, n: NodeId) -> bool {
        self.overlays_are_current() && !self.overlays.known.is_empty() && {
            let new = Known::new(self, n);
            self.overlays.known.iter().any(|old| new.is(old))
        }
    }

    /// A rule hid a modal: Undo has a mark to take away.
    fn note_hidden_by_rule(&mut self, n: NodeId) {
        let marked = &mut self.overlays_state().marked;
        if !marked.contains(&n) { marked.push(n); }
    }

    /// Is something of this document hidden?
    fn overlays_gone(&self) -> bool {
        self.ruled() || self.overlays_are_current() && !self.overlays.known.is_empty()
    }
}

/// What keeps the page from scrolling.
#[derive(Clone, Copy)]
struct Lock {
    /// Its own styles: it is not to scroll whatever the user does.
    styles: bool,
    /// Those, or something that may as well be there for another end.
    any: bool,
    /// Freed at an earlier wish: the styles are what is left of that.
    already: bool,
}

fn html_or_body(doc: &Document, n: NodeId) -> bool {
    Some(n) == doc.html_element() || Some(n) == doc.body()
}

/// `n` and what it is in, in the tree that is rendered.
fn ancestors(doc: &Document, n: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(Some(n), |&n| doc.flat_parent(n).or_else(|| doc.shadow_host(n)))
}

/// Are there more elements below `root`, and in the frames there, than are
/// looked at?
fn is_too_large(page: &Page, root: NodeId) -> bool {
    fn count(page: &Page, root: NodeId, seen: &mut usize) {
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            *seen += 1;
            if *seen > NODES { return; }
            if let Some(child) = frame_page(page, n) { count(child, Document::ROOT, seen); }
            stack.extend(page.doc.flat_children(n));
        }
    }
    let mut seen = 0;
    count(page, root, &mut seen);
    seen > NODES
}

/// The page in the frame `n`, when it is in this process.
fn frame_page(page: &Page, n: NodeId) -> Option<&Page> {
    if !matches!(page.doc.tag(n), Some("iframe" | "frame")) { return None; }
    page.frames.get(n).and_then(|c| c.page.as_deref())
}

/// A frame of another process, or one still to come, that takes some room;
/// or one with such a frame in it.
fn is_unreadable(page: &Page, n: NodeId) -> bool {
    matches!(page.doc.tag(n), Some("iframe" | "frame")) && rendered(page, n) && page.layout_rect_of(n).is_some_and(|r| r.w * r.h >= 2000.0)
        && (page.frames.get(n).is_none_or(|c| c.is_elsewhere())
            || frame_page(page, n).is_some_and(|p| p.doc.body().is_some_and(|b| any_below(&p.doc, b, |n| is_unreadable(p, n)))))
}

/// Does `test` hold for `root` or for something rendered below it? Of a tree
/// that is too large it is not known: false.
fn any_below(doc: &Document, root: NodeId, test: impl FnMut(NodeId) -> bool) -> bool {
    any_of(doc, root, NODES, test)
}

/// The same with `most` elements looked at.
fn any_of(doc: &Document, root: NodeId, most: usize, mut test: impl FnMut(NodeId) -> bool) -> bool {
    let mut stack = vec![root];
    let mut seen = 0;
    while let Some(n) = stack.pop() {
        seen += 1;
        if seen > most { return false; }
        if doc.element(n).is_some() && test(n) { return true; }
        stack.extend(doc.flat_children(n));
    }
    false
}

/// Does `n` take half of the area of `root` or more?
fn fills(page: &Page, n: NodeId, root: NodeId) -> bool {
    let area = |n| page.layout_rect_of(n).map_or(0.0, |r| r.w * r.h);
    area(root) > 0.0 && area(n) * 2.0 >= area(root)
}

/// Is there a field for a password or a payment below `root`, or a frame
/// that may take one? However large it is: such a thing is never hidden.
fn asks_sign_in(page: &Page, root: NodeId) -> bool {
    any_of(&page.doc, root, usize::MAX, |n| is_sign_in(page, n))
}

fn is_sign_in(page: &Page, n: NodeId) -> bool {
    let doc = &page.doc;
    let has = |name: &str, words: &[&str]| doc.attr(n, name).is_some_and(|v| {
        v.split(|c: char| c.is_ascii_whitespace() || c == ';').any(|w| words.iter().any(|x| w.eq_ignore_ascii_case(x)))
    });
    match doc.tag(n) {
        Some("input") => has("type", &["password"]) || has("autocomplete", &["username", "current-password", "new-password", "one-time-code"])
            || doc.attr(n, "autocomplete").is_some_and(|v| v.split_ascii_whitespace().any(|w| w.to_ascii_lowercase().starts_with("cc-"))),
        Some("iframe" | "frame") => has("allow", &["payment"])
            || frame_page(page, n).is_some_and(|p| p.doc.body().is_some_and(|b| asks_sign_in(p, b))),
        _ => false,
    }
}

fn holds_typed(page: &Page, root: NodeId) -> bool {
    page.doc.user_entry_nodes().any(|n| contains(&page.doc, root, n))
        || page.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.holds_user_entry()) && contains(&page.doc, root, c.node))
}

/// Does it ask for consent, or have a word of it? More is taken for that here
/// than by [`crate::consent::detect`], which presses buttons.
fn talks_of_consent(page: &Page, root: NodeId) -> bool {
    use crate::consent::ButtonKind::{Accept, AcceptAll, Reject};
    let (mut yes, mut no) = (false, false);
    is_consent_text(&visible_text(page, root, TEXT)) || any_below(&page.doc, root, |n| {
        if frame_page(page, n).is_some_and(|p| p.doc.body().is_some_and(|b| talks_of_consent(p, b))) { return true; }
        let kind = if is_button_like(&page.doc, n) && rendered(page, n) { classify_button(&accessible_name(&page.doc, n)) } else { None };
        yes |= kind == Some(Accept);
        no |= kind == Some(Reject);
        kind == Some(AcceptAll) || yes && no
    })
}

/// Does it say of cookies, with a button that answers? (By what the button
/// shows as well: what it is called can be a sentence, or offer a payment,
/// and [`crate::consent::detect`] leaves both alone, as it is to press them.
/// Some keep those out of sight, and show others without a name, their words
/// drawn: then the ones out of sight tell what it is.)
fn asks_consent(page: &Page, root: NodeId) -> bool {
    use crate::consent::ButtonKind::{Accept, AcceptAll, Reject};
    let shown = |n| page.layout_rect_of(n).is_some_and(|r| r.w * r.h >= 1.0);
    let names = |n| [accessible_name(&page.doc, n), visible_text(page, n, 200)];
    let button = |n| is_button_like(&page.doc, n);
    is_consent_text(&visible_text(page, root, TEXT)) && {
        let drawn = any_below(&page.doc, root, |n| button(n) && page.doc.tag(n) != Some("a") && shown(n) && names(n).iter().all(|t| t.trim().is_empty()));
        any_below(&page.doc, root, |n| {
            button(n) && (drawn || shown(n)) && names(n).iter()
                .flat_map(|name| [name.as_str(), name.split(':').next().unwrap_or("")])
                .any(|name| matches!(classify_button(name), Some(Accept | AcceptAll | Reject)))
        })
    }
}

/// A control whose name says that it closes what it is in.
fn closes(page: &Page, n: NodeId) -> bool {
    const NAMES: &[&str] = &["×", "✕", "✖", "x", "not now", "no thanks", "maybe later", "ahora no", "no, gracias", "plus tard", "non merci", "nicht jetzt", "nein danke", "non ora", "agora não"];
    const STARTS: &[&str] = &["close", "dismiss", "cancel", "cerrar", "cancelar", "fermer", "annuler", "schließen", "abbrechen", "chiudi", "annulla", "fechar", "sluiten"];
    if !is_button_like(&page.doc, n) || !rendered(page, n) { return false; }
    let name = accessible_name(&page.doc, n).to_lowercase();
    NAMES.contains(&name.as_str()) || STARTS.iter().any(|s| name.starts_with(s))
}

/// What the element is for, when it is not to be hidden and nobody has to be told.
fn is_needed(page: &Page, root: NodeId) -> bool {
    let doc = &page.doc;
    // (A tap elsewhere closes these.)
    if matches!(doc.popover_open_mode(root), Some("auto" | "hint")) { return true; }
    any_below(doc, root, |n| {
        let role = doc.attr(n, "role").unwrap_or("");
        let menu = doc.tag(n) == Some("nav") || matches!(role, "menu" | "menubar" | "listbox" | "navigation" | "combobox" | "tooltip");
        let work = matches!(doc.tag(n), Some("video" | "canvas" | "textarea")) || role == "application"
            || doc.attr(n, "contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false"));
        (menu || work) && fills(page, n, root)
    })
}

/// The modal dialog that holds the rest of the document inert.
fn top_modal(doc: &Document) -> Option<NodeId> {
    doc.top_layer.iter().rev().copied().find(|&n| doc.is_modal(n) && doc.browser_mark(n) != Some(BrowserMark::Hide))
}

struct Layer {
    root: NodeId,
    /// Points where it is on top.
    points: usize,
    backdrop: bool,
}

/// One search, with what it read of the page.
struct Look {
    by: By,
    /// Length of the page's text, once it was asked for.
    text: Option<usize>,
    is_page: HashMap<NodeId, bool>,
    /// Something that takes room over the page is there with reason.
    kept: bool,
    /// The cookie dialog, when the user asks: it goes whatever room it takes.
    consent: Option<NodeId>,
}

impl Look {
    fn new(by: By) -> Look {
        Look { by, text: None, is_page: HashMap::new(), kept: false, consent: None }
    }

    fn text(&mut self, page: &Page) -> usize {
        *self.text.get_or_insert_with(|| page.doc.body().map_or(0, |b| visible_text(page, b, TEXT).len()))
    }

    /// Is it the page itself, or most of it?
    fn is_page(&mut self, page: &Page, n: NodeId) -> bool {
        if let Some(&known) = self.is_page.get(&n) { return known; }
        let (own, text) = (visible_text(page, n, TEXT).len(), self.text(page));
        let is = own > 0 && (own * 10 > text * 4 || text.saturating_sub(own) < 200)
            || any_below(&page.doc, n, |n| page.doc.tag(n) == Some("main") || page.doc.attr(n, "role") == Some("main"));
        self.is_page.insert(n, is);
        is
    }

    /// The outermost box over the page that `hit` is in.
    fn layer_of(&mut self, page: &Page, hit: NodeId) -> Option<NodeId> {
        let doc = &page.doc;
        let raised: Vec<NodeId> = ancestors(doc, hit).filter(|&n| doc.element(n).is_some() && !html_or_body(doc, n) && raised(page, n)).collect();
        raised.into_iter().rev().find(|&n| !self.is_page(page, n))
    }

    /// What is on top of the page now.
    fn layers(&mut self, page: &Page) -> Vec<Layer> {
        let modal = top_modal(&page.doc);
        let mut layers: Vec<Layer> = Vec::new();
        for i in 0..POINTS {
            let at = |i: usize, of: usize, size: f32| size * (0.02 + 0.96 * (i as f32 + 0.5) / of as f32);
            let (x, y) = (at(i % COLUMNS, COLUMNS, page.viewport.width), at(i / COLUMNS, ROWS, page.viewport.height));
            // (Beside a modal dialog nothing is hit: its backdrop is there.)
            let Some(root) = page.node_at_viewport(x, y).and_then(|hit| self.layer_of(page, hit)).or(modal) else { continue };
            if page.doc.hidden_by_browser(root) { continue; }
            match layers.iter_mut().find(|l| l.root == root) {
                Some(l) => l.points += 1,
                None => layers.push(Layer { root, points: 1, backdrop: is_backdrop(page, root) }),
            }
        }
        layers
    }

    /// How much this looks like something put in the user's way: 0 when it
    /// is in nobody's.
    fn score(&self, page: &Page, layer: &Layer, dimmed: usize, lock: Lock) -> u32 {
        let covered = layer.points + dimmed;
        let modal = top_modal(&page.doc) == Some(layer.root);
        if !(lock.any || modal || covered * 10 >= POINTS * 6) { return 0; }
        let share: u32 = match covered * 100 / POINTS { 80.. => 3, 50.. => 2, 25.. => 1, _ => 0 };
        let fixed = page.styles.get(layer.root).is_some_and(|s| s.position == Position::Fixed) || page.doc.top_layer.contains(&layer.root);
        let shut = any_below(&page.doc, layer.root, |n| closes(page, n));
        share + 1 + u32::from(fixed) + 2 * u32::from(lock.any) + 2 * u32::from(modal) + u32::from(dimmed > 0) + u32::from(!shut)
    }

    /// What is to be hidden of what is on top now.
    fn choose(&mut self, page: &Page, lock: Lock, before: bool) -> Result<Vec<NodeId>, Left> {
        let (by, anyway) = (self.by, self.by.anyway());
        let layers = self.layers(page);
        let dimmed: usize = layers.iter().filter(|l| l.backdrop).map(|l| l.points).sum();
        let modal = top_modal(&page.doc);
        let bars: Vec<Option<bool>> = layers.iter().map(|l| bar(page, l.root)).collect();
        let only_bars = layers.iter().zip(&bars).all(|(l, bar)| l.backdrop || bar.is_some());
        // (With the sheet gone, what is left at the bottom is the page's own.)
        let low_sheet = only_bars && (dimmed > 0 || lock.styles && !lock.already && !before);
        let mut chosen = Vec::new();
        for (layer, bar) in layers.iter().zip(&bars).filter(|(l, _)| !l.backdrop) {
            // (Not a header with a word about cookies in it.)
            let consent = self.consent.is_some_and(|c| contains(&page.doc, c, layer.root) || contains(&page.doc, layer.root, c) && fills(page, c, layer.root))
                && !(bar.is_some() && any_below(&page.doc, layer.root, |n| matches!(page.doc.tag(n), Some("header" | "nav")) || page.doc.attr(n, "role") == Some("banner")));
            let known = page.was_taken_away(layer.root);
            let back = known || consent;
            if by == By::Again && !back {
                self.kept |= bar.is_none();
                continue;
            }
            // Headers, players and carts at an edge leave the page usable,
            // whatever it listens for; a low sheet over a dimmed page, or one
            // whose styles lock it, does not.
            if !back && bar.is_some_and(|bottom| !(bottom && low_sheet)) { continue; }
            if !back && layer.points * 4 < POINTS && dimmed == 0 && bar.is_none() && modal != Some(layer.root) { continue; }
            if asks_sign_in(page, layer.root) { return Err(Left::SignIn); }
            if holds_typed(page, layer.root) { return Err(Left::Typed); }
            // (A backdrop that came in the click may be all that was seen of it.)
            let opened = page.overlays_are_current() && page.overlays.opened.iter().any(|&o| {
                layers.iter().filter(|l| l.backdrop || l.root == layer.root).any(|l| contains(&page.doc, l.root, o) || contains(&page.doc, o, l.root))
            });
            if !known && opened && (by == By::Site || any_below(&page.doc, layer.root, |n| closes(page, n))) { return Err(Left::Opened); }
            let enough = if by == By::Site { PLAIN } else { ENOUGH };
            let plain = by != By::Site || back || !may_be_of_use(page, layer.root) && (lock.styles || modal == Some(layer.root) || page.viewport_scroll_end().1 >= 1.0);
            if !plain || is_needed(page, layer.root) || !back && self.score(page, layer, dimmed, lock) < enough {
                self.kept = true;
                continue;
            }
            if !anyway && is_too_large(page, layer.root) { return Err(Left::Large); }
            if !anyway && any_below(&page.doc, layer.root, |n| is_unreadable(page, n)) { return Err(Left::Frame); }
            chosen.push(layer.root);
        }
        // A frame that lies on one of them may be what it is for.
        if !anyway && layers.iter().filter(|l| l.points >= 2 && !l.backdrop && !chosen.contains(&l.root)).any(|l| {
            let Some(r) = viewport_rect(page, l.root) else { return false };
            let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
            chosen.iter().any(|&n| viewport_rect(page, n).is_some_and(|c| x >= c.x && x <= c.x + c.w && y >= c.y && y <= c.y + c.h))
                && any_below(&page.doc, l.root, |n| is_unreadable(page, n))
        }) {
            return Err(Left::Frame);
        }
        // A backdrop goes with what it was for.
        if !chosen.is_empty() || before || lock.styles && !self.kept {
            chosen.extend(layers.iter().filter(|l| l.backdrop).map(|l| l.root));
        }
        // A few words over all of the page are a wall, and the user sees it.
        if by.user() && chosen.is_empty() && !self.kept {
            chosen.extend(layers.iter().filter(|l| l.backdrop && !visible_text(page, l.root, 200).trim().is_empty() && self.score(page, l, 0, lock) >= ENOUGH).map(|l| l.root));
        }
        Ok(chosen)
    }
}

/// Is there something in it for the user to fill in, or that cannot be read?
/// Did the user press in it? (Nobody asked for it to go.)
fn may_be_of_use(page: &Page, root: NodeId) -> bool {
    page.user_activation_active() || is_too_large(page, root)
        || page.overlays_pressed_on().is_some_and(|n| contains(&page.doc, root, n))
        || any_below(&page.doc, root, |n| match page.doc.tag(n) {
            Some("select" | "textarea" | "iframe" | "frame" | "object" | "embed" | "video") => true,
            Some("input") => !page.doc.attr(n, "type").is_some_and(|t| ["hidden", "button", "submit", "image", "reset"].iter().any(|b| t.eq_ignore_ascii_case(b))),
            _ => page.doc.attr(n, "contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false")) || matches!(page.doc.attr(n, "role"), Some("textbox" | "radio" | "checkbox" | "switch" | "slider" | "option")),
        })
}

/// A box over all of the page with nothing in it.
fn is_backdrop(page: &Page, n: NodeId) -> bool {
    let (w, h) = (page.viewport.width, page.viewport.height);
    let Some(r) = viewport_rect(page, n) else { return false };
    r.x <= w * 0.03 && r.y <= h * 0.03 && r.x + r.w >= w * 0.97 && r.y + r.h >= h * 0.97
        && visible_text(page, n, 200).trim().len() < 40
        && !any_below(&page.doc, n, |n| matches!(page.doc.tag(n), Some("a" | "nav" | "iframe" | "frame" | "object" | "embed" | "img" | "svg" | "video" | "canvas" | "input" | "select" | "textarea" | "button")))
}

/// A low box along the top (`false`) or the bottom (`true`) of the viewport.
fn bar(page: &Page, n: NodeId) -> Option<bool> {
    let r = viewport_rect(page, n)?;
    let (w, h) = (page.viewport.width, page.viewport.height);
    if r.h >= h * 0.25 { return None; }
    if r.y + r.h >= h * 0.98 { Some(true) } else if r.y <= h * 0.02 { Some(false) } else { None }
}

/// Does a list of the page's own scroll in the middle of the viewport, under
/// whatever is over it? Then the page is not meant to. (What is over it often
/// scrolls as well, and says nothing of the page.)
fn has_own_scroller(page: &Page, look: &mut Look) -> bool {
    let (w, h) = (page.viewport.width, page.viewport.height);
    page.nodes_at_viewport(w / 2.0, h / 2.0).into_iter().any(|hit| ancestors(&page.doc, hit).any(|n| {
        !html_or_body(&page.doc, n) && page.styles.get(n).is_some_and(|s| matches!(s.overflow_y, Overflow::Auto | Overflow::Scroll))
            && page.layout_rect_of(n).is_some_and(|r| r.w * r.h >= w * h * 0.6)
            && look.layer_of(page, n).is_none()
    }))
}

/// The box the page scrolls in when that is not the viewport, and something
/// keeps it from scrolling: it is under the middle of the viewport, takes most
/// of it, has most of the page in it and more than it shows.
fn locked_scroller(page: &Page, look: &mut Look) -> Option<NodeId> {
    let (w, h) = (page.viewport.width, page.viewport.height);
    let doc = &page.doc;
    let locked = |n: NodeId| {
        if html_or_body(doc, n) || !page.styles.get(n).is_some_and(|s| matches!(s.overflow_y, Overflow::Hidden | Overflow::Clip)) { return false; }
        let Some(r) = viewport_rect(page, n) else { return false };
        let seen = ((r.x + r.w).min(w) - r.x.max(0.0)).max(0.0) * ((r.y + r.h).min(h) - r.y.max(0.0)).max(0.0);
        // (Pages that slide their sections by script move them in such a box.)
        seen >= w * h * 0.6 && hidden_below(page, n) >= h * 0.2
            && !doc.flat_children(n).into_iter().any(|c| page.styles.get(c).is_some_and(|s| s.has_transform()))
    };
    for hit in page.nodes_at_viewport(w / 2.0, h / 2.0) {
        if let Some(n) = ancestors(doc, hit).find(|&n| locked(n)) {
            if look.is_page(page, n) { return Some(n); }
        }
    }
    None
}

/// How much more there is in `n` than it shows, up and down.
fn hidden_below(page: &Page, n: NodeId) -> f32 {
    let Some((b, port, axes)) = page.layout.scrollport(&page.doc, n) else { return 0.0 };
    let area = crate::scrolling_area(b);
    axes.pair((area.0.max(b.scroll_width), area.1.max(b.scroll_height))).1 - port.h
}

impl Engine {
    /// The innermost box over the page at three points of it. Asked before
    /// and after a click of the user, for [`Engine::note_opened`].
    pub(crate) fn over_page(&self, page: &Page) -> [Option<NodeId>; 3] {
        let (w, h) = (page.viewport.width, page.viewport.height);
        [0.2, 0.5, 0.85].map(|y| {
            let hit = page.node_at_viewport(w / 2.0, h * y).or_else(|| top_modal(&page.doc))?;
            ancestors(&page.doc, hit).find(|&n| page.doc.element(n).is_some() && !html_or_body(&page.doc, n) && raised(page, n))
        })
    }

    /// What is over the page after a click and was not before is what the
    /// user opened.
    pub(crate) fn note_opened(&self, page: &mut Page, before: [Option<NodeId>; 3]) {
        for new in self.over_page(page).into_iter().flatten().filter(|n| !before.contains(&Some(*n))) {
            let opened = &mut page.overlays_state().opened;
            opened.retain(|&n| n != new);
            if opened.len() == 8 { opened.remove(0); }
            opened.push(new);
        }
    }

    /// Hide what keeps the user from the page and let it scroll. `anyway`:
    /// also what [`Left::Frame`] and [`Left::Large`] are about.
    /// What was hidden goes again if it comes back (see
    /// [`Engine::look_for_overlays`]).
    pub fn remove_overlays(&self, page: &mut Page, anyway: bool) -> Removed {
        let done = self.clear_page(page, By::User { anyway });
        if done.hidden > 0 || done.freed {
            page.watch_overlays();
            self.overlay_frames_follow(page);
        }
        done
    }

    fn clear_page(&self, page: &mut Page, by: By) -> Removed {
        let mut done = Removed::default();
        if page.doc.fullscreen_element().is_some() { return done; }
        self.restyle(page);
        let was = page.page_scroll;
        page.overlays_state();
        let already = page.overlays_freed();
        let mut look = Look::new(by);
        // Something of this page is gone, so its lock has nothing to be for.
        let gone = page.overlays_gone();
        let site = page.standing_site();
        let (unlock, ignore) = (site.is_some_and(|s| s.unlock_scroll), site.is_some_and(|s| s.ignore_touch));
        if !by.user() && !gone && !unlock && !ignore && look.layers(page).iter().all(|l| bar(page, l.root).is_some()) { return done; }
        // A box of the page scrolls in its place, and not now. (That it did
        // before is what tells a lock from a design.)
        let inner = if page.viewport_scroll_end().1 < 1.0 && !has_own_scroller(page, &mut look) { locked_scroller(page, &mut look) } else { None };
        let held = inner.is_some_and(|n| page.scrolled_before(n) || self.element_scroll(page, n).is_some_and(|s| s.0 .1 > 0.0));
        let (freeing, styles, needs_overlay) = if inner.is_some() { (Vec::new(), held, true) } else { self.free_page(page, &mut done, &mut look) };
        let roots: Vec<NodeId> = [Some(Document::ROOT), page.doc.html_element(), page.doc.body()].into_iter().flatten().collect();
        // (A page can stop the finger and the wheel instead. So does one with
        // a map or a carousel: alone it says nothing.)
        let stops = page.script.host.as_ref().is_some_and(|h| h.root_stops_scroll(&roots)) && (page.viewport_scroll_end().1 >= 1.0 || has_own_scroller(page, &mut look));
        // (Nor does it when nobody asked.)
        let lock = Lock { styles, any: styles || by != By::Site && (already || stops), already };
        let find_consent = |page: &Page| crate::consent::detect(page).map(|d| d.frames.first().copied().unwrap_or(d.root));
        let part_of = |page: &Page, n: NodeId, c: NodeId| contains(&page.doc, n, c) || contains(&page.doc, c, n);
        let mut consent = if by.user() { find_consent(page) } else { None };
        look.consent = consent;
        let mut hidden: Vec<NodeId> = Vec::new();
        let mut once: Vec<NodeId> = Vec::new();
        let mut asks = false;
        let mut back = false;
        let known_before = page.overlays_state().known.clone();
        for _ in 0..ROUNDS {
            match look.choose(page, lock, gone && !by.user() || !hidden.is_empty()) {
                Ok(found) if found.is_empty() => break,
                Ok(found) => {
                    if by == By::Site {
                        consent = consent.or_else(|| find_consent(page));
                        if found.iter().any(|&n| consent.is_some_and(|c| part_of(page, n, c)) || talks_of_consent(page, n)) {
                            look.kept = true;
                            break;
                        }
                    }
                    for n in found {
                        asks |= asks_consent(page, n);
                        if consent.is_some_and(|c| part_of(page, n, c)) || is_too_large(page, n) || any_below(&page.doc, n, |n| is_unreadable(page, n)) || talks_of_consent(page, n) {
                            once.push(n);
                        }
                        let known = Known::new(page, n);
                        let all = &mut page.overlays_state().known;
                        if all.iter().any(|old| known.is(old)) { back = true; } else {
                            if all.len() == KNOWN { all.remove(0); }
                            all.push(known);
                        }
                        page.doc.set_browser_mark(n, Some(BrowserMark::Hide));
                        hidden.push(n);
                    }
                    self.restyle(page);
                }
                Err(left) => {
                    done.left = Some(left);
                    break;
                }
            }
        }
        // (Freed before, a page can be fixed in place again.)
        // Or it can have got listeners since that stop it: the others no longer do.
        let again = already && stops;
        let inside = inner.filter(|_| !hidden.is_empty() || gone || unlock);
        let newly = !already || !freeing.is_empty() || again || inside.is_some();
        let loose = lock.styles || again || ignore && stops && !already || inside.is_some();
        // (Nobody asked: a lock goes with what it was for, or by a rule.)
        let asked = by.user() || gone || unlock || ignore;
        // What stays has the page locked with reason.
        if done.left.is_some() || hidden.is_empty() && (look.kept || !loose || !newly || needs_overlay && !gone && !unlock || !asked) {
            for (n, old) in freeing { page.doc.set_browser_mark(n, old); }
            page.overlays_state().known = known_before;
            for n in hidden { page.doc.set_browser_mark(n, None); }
            self.restyle(page);
            return Removed { left: done.left, ..Removed::default() };
        }
        done.hidden = hidden.len();
        done.once = !once.is_empty();
        page.overlays.once.extend(once);
        done.consent = asks || consent.is_some_and(|c| hidden.iter().any(|&n| part_of(page, n, c)));
        if back {
            let rules = hidden.iter().filter_map(|&n| selector::rule_for(page, n, &hidden)).collect();
            page.add_session_rules(rules);
        }
        let mut marks: Vec<NodeId> = freeing.into_iter().map(|(n, _)| n).collect();
        if let Some(n) = inside {
            page.doc.set_browser_mark(n, Some(BrowserMark::Scroll));
            marks.push(n);
        }
        if !hidden.is_empty() { marks.extend(self.reach_page(page, &mut look)); }
        marks.extend(hidden);
        let unpressed: Vec<NodeId> = [page.doc.html_element(), page.doc.body()].into_iter().flatten()
            .filter(|&n| page.doc.browser_mark(n).is_none() && page.styles.get(n).is_some_and(|s| s.pointer_events == PointerEvents::None)).collect();
        for n in unpressed {
            page.doc.set_browser_mark(n, Some(BrowserMark::Press));
            marks.push(n);
        }
        if lock.any || loose || stops {
            done.freed = newly;
            page.overlays.freed = true;
            page.overlays.was.get_or_insert(was);
            if let Some(host) = page.script.host.as_mut() { host.set_yielding(&roots); }
        }
        page.overlays.marked.extend(marks);
        self.overlays_changed(page);
        self.tell_videos(page, true);
        done
    }

    /// Is the page kept from scrolling? With the marks that let it, when it
    /// takes more than not listening to its `overflow`; and whether that says
    /// something only together with an overlay.
    fn free_page(&self, page: &mut Page, done: &mut Removed, look: &mut Look) -> (Vec<(NodeId, Option<BrowserMark>)>, bool, bool) {
        let scrolls = |page: &Page| page.viewport_scroll_end().1 >= 1.0;
        let clipped = self.declared_scroll_lock(page).1;
        let roots: Vec<(NodeId, Option<BrowserMark>)> = [page.doc.html_element(), page.doc.body()].into_iter().flatten()
            .map(|n| (n, page.doc.browser_mark(n))).filter(|(_, mark)| *mark != Some(BrowserMark::Free)).collect();
        let fixed = roots.iter().map(|r| r.0).find(|&n| page.styles.get(n).is_some_and(|s| s.position == Position::Fixed));
        if fixed.is_none() && (!clipped || scrolls(page)) { return (Vec::new(), clipped, false); }
        if has_own_scroller(page, look) { return (Vec::new(), false, false); }
        // (The usual way to keep the place: `top` is minus the scroll.)
        let top = fixed.and_then(|n| page.styles.get(n)).and_then(|s| match s.inset.top {
            rabbithole_style::Length::Px(top) if top < 0.0 => Some(-top),
            _ => None,
        });
        for &(n, _) in &roots { page.doc.set_browser_mark(n, Some(BrowserMark::Free)); }
        self.restyle(page);
        if scrolls(page) {
            done.scroll_to = top;
            return (roots, true, fixed.is_none());
        }
        for (n, old) in roots { page.doc.set_browser_mark(n, old); }
        self.restyle(page);
        (Vec::new(), false, false)
    }

    /// The part of the page an overlay had made `inert` can be used again.
    fn reach_page(&self, page: &mut Page, look: &mut Look) -> Vec<NodeId> {
        let mut inert: Vec<NodeId> = page.doc.descendants(Document::ROOT)
            .filter(|&n| page.doc.attr(n, "inert").is_some() && page.doc.browser_mark(n).is_none()).collect();
        // (With what is beside it: a header, a footer.)
        if inert.is_empty() { return inert; }
        let text = look.text(page);
        let around: Vec<_> = inert.iter().filter(|&&n| visible_text(page, n, TEXT).len() * 10 > text * 4).map(|&n| page.doc.parent(n)).collect();
        inert.retain(|&n| around.contains(&page.doc.parent(n)));
        for &n in &inert { page.doc.set_browser_mark(n, Some(BrowserMark::Reach)); }
        inert
    }

    /// Is something hidden or freed in this page?
    pub fn overlays_removed(&self, page: &Page) -> bool {
        page.ruled() || page.ruled_in_frames() || page.overlays_are_current() && (page.overlays.freed || !page.overlays.marked.is_empty())
    }

    /// Undo what [`Engine::remove_overlays`] did, every time it was asked.
    /// Returns where the page was, when it could not be scrolled.
    pub fn show_overlays(&self, page: &mut Page) -> Option<(f32, f32)> {
        for n in std::mem::take(&mut page.overlays_state().marked) { page.doc.set_browser_mark(n, None); }
        page.overlays.freed = false;
        page.overlays.known.clear();
        page.overlays.once.clear();
        for n in page.doc.browser_marked(BrowserMark::Keep) { page.doc.set_browser_mark(n, None); }
        page.pause_overlays();
        self.overlay_frames_follow(page);
        if let Some(host) = page.script.host.as_mut() { host.set_yielding(&[]); }
        self.overlays_changed(page);
        self.tell_videos(page, false);
        page.overlays.was.take()
    }

    /// The page may keep its videos still for as long as it thinks that
    /// something is over them.
    fn tell_videos(&self, page: &mut Page, alone: bool) {
        if std::mem::replace(&mut page.overlays_state().videos_alone, alone) == alone && !alone { return; }
        let Some(mut host) = page.script.host.take() else { return };
        host.videos_left_alone(&mut crate::scripting::EngineEnv { engine: self, page }, alone);
        page.script.host = Some(host);
    }

    fn overlays_changed(&self, page: &mut Page) {
        // (Kept by the generation of the styles, which may be the same.)
        page.pointer.touch_action_cache.set(None);
        *page.pointer.touch_areas_cache.borrow_mut() = None;
        self.restyle(page);
        // (No script did it, so nothing else says that boxes came or went.)
        if let Some(host) = page.script.host.as_mut() { host.invalidate_rendering(); }
    }
}
