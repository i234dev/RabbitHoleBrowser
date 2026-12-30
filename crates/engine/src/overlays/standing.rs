//! What goes on after the user asked once: what was taken away and comes back
//! goes again, and on a site the user chose ("Always on this site") the rules
//! kept for it hold and what plainly is a wall goes without being asked.
//!
//! * A rule holds as part of the cascade: what it matches is never seen.
//! * For the rest nothing is searched on a clock. The styles of each flush say
//!   that something may have come over the page ([`Watch::hit`]); that arms
//!   one look, some time later, and looks that find nothing are put further
//!   and further apart. A page at rest has no timer.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rabbithole_css::Stylesheet;
use rabbithole_dom::{BrowserMark, Document, Mutation, MutationLog, NodeId};
use rabbithole_style::cascade::UserHidden;
use rabbithole_style::{ComputedStyle, Overflow, Position};

use super::{asks_sign_in, holds_typed, html_or_body, selector, By, Removed};
use crate::{Engine, Page};

/// What the user keeps for the site of a page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Site {
    /// Selectors ([`super::valid_rule`]) of what is hidden.
    pub hide: Vec<String>,
    pub unlock_scroll: bool,
    pub ignore_touch: bool,
}

/// The sites the user chose, with the rules of each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sites(std::collections::BTreeMap<String, super::rules::Rules>);

impl Sites {
    /// From the registrable site of each and the text of its rules.
    pub fn new<'a>(sites: impl IntoIterator<Item = (&'a String, &'a String)>) -> Sites {
        Sites(sites.into_iter().map(|(site, text)| (site.clone(), super::rules::Rules::parse(text, &super::valid_rule).0)).collect())
    }

    fn of(&self, host: &str) -> Option<Arc<Site>> {
        let site = rabbithole_net::site_of(host);
        let on = self.0.get(&site)?.for_site(&site).on_host(host);
        Some(Arc::new(Site { hide: on.hide, unlock_scroll: on.unlock_scroll, ignore_touch: on.ignore_touch }))
    }
}

/// Boxes remembered because they no longer scroll.
const STOPPED: usize = 8;
/// Rules added in a document for what came back to it.
const SESSION_RULES: usize = 16;
/// A press of the user explains what comes over the page for this long.
const PRESS: Duration = Duration::from_secs(1);

/// What a style says may be over the page.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Hit {
    /// Something small or usual: a badge, a header that moves.
    Slow,
    /// Something new in front of the page, or the page is locked.
    Fast,
}

/// When to look, for the hits there are.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    due: Option<Instant>,
    /// Time to the next look, doubled by each that finds nothing.
    wait: Duration,
    last: Option<Instant>,
    /// Looks since this time.
    minute: Option<(Instant, u32)>,
}

impl Watch {
    /// From the hit to the look: the rest of what comes with it is there.
    const SETTLE: Duration = Duration::from_millis(100);
    const FIRST: Duration = Duration::from_millis(250);
    const LONGEST: Duration = Duration::from_secs(4);
    const LONGEST_SLOW: Duration = Duration::from_secs(16);
    const PER_MINUTE: u32 = 20;

    pub(crate) fn hit(&mut self, hit: Hit, now: Instant) {
        let wait = match hit {
            Hit::Fast => self.wait.min(Self::LONGEST),
            Hit::Slow => self.wait,
        };
        let mut due = now + Self::SETTLE;
        if let Some(last) = self.last { due = due.max(last + wait); }
        if let Some((from, n)) = self.minute.filter(|m| m.1 >= Self::PER_MINUTE) {
            debug_assert!(n <= Self::PER_MINUTE);
            due = due.max(from + Duration::from_secs(60));
        }
        self.due = Some(self.due.map_or(due, |d| d.min(due)));
    }

    /// Is it time? Then the look is taken as done.
    fn take(&mut self, now: Instant) -> bool {
        if self.due.is_none_or(|d| d > now) { return false; }
        self.due = None;
        self.last = Some(now);
        match &mut self.minute {
            Some((from, n)) if now.duration_since(*from) < Duration::from_secs(60) => *n += 1,
            minute => *minute = Some((now, 1)),
        }
        true
    }

    fn found(&mut self, something: bool) {
        self.wait = if something { Self::FIRST } else { (self.wait * 2).clamp(Self::FIRST, Self::LONGEST_SLOW) };
    }
}

/// What holds in a page: none in most of them.
#[derive(Debug)]
pub(crate) struct Standing {
    /// The site is one the user chose.
    site: Option<Arc<Site>>,
    /// The user wants to see this page as it is.
    paused: bool,
    /// Rules of this document alone.
    session: Vec<String>,
    /// The sheets are to be collected again: the rules are others.
    changed: bool,
    sheet: Option<Stylesheet>,
    pub(crate) watch: Watch,
    /// What the rules hide, and whether it would be seen without them.
    ruled: HashMap<NodeId, bool>,
    /// The last press of the user, and what was under it.
    pressed: Option<Instant>,
    pressed_on: Option<NodeId>,
    /// The listeners there were when it was last seen that the page is free.
    listeners: Option<(u64, u64)>,
    /// Boxes that scrolled and were kept from it since.
    stopped: Vec<NodeId>,
}

impl Standing {
    fn new(site: Option<Arc<Site>>) -> Standing {
        let changed = site.is_some();
        Standing { site, paused: false, session: Vec::new(), changed, sheet: None, watch: Watch::default(), ruled: HashMap::new(), pressed: None, pressed_on: None, listeners: None, stopped: Vec::new() }
    }

    fn selectors(&self) -> Vec<String> {
        if self.paused { return Vec::new(); }
        let mut all: Vec<String> = self.site.iter().flat_map(|s| s.hide.iter()).cloned().collect();
        for s in &self.session {
            if !all.contains(s) { all.push(s.clone()); }
        }
        all
    }
}

/// A new style that may be of something over the page.
fn style_hit(doc: &Document, n: NodeId, old: Option<&ComputedStyle>, new: Option<&ComputedStyle>) -> Option<Hit> {
    let new = new.filter(|s| !s.display.is_none())?;
    if html_or_body(doc, n) {
        let locks = |s: &ComputedStyle| s.position == Position::Fixed || matches!(s.overflow_y, Overflow::Hidden | Overflow::Clip);
        return (locks(new) && !old.is_some_and(locks)).then_some(Hit::Fast);
    }
    let front = |s: &ComputedStyle| s.position == Position::Fixed || doc.top_layer.contains(&n);
    let over = |s: &ComputedStyle| front(s) || s.position == Position::Sticky || s.position == Position::Absolute && s.z_index.unwrap_or(0) >= 10;
    if !over(new) { return None; }
    let seen = |s: &ComputedStyle| !s.display.is_none() && s.visibility == rabbithole_style::Visibility::Visible && s.opacity > 0.01;
    match old {
        Some(old) if over(old) && seen(old) == seen(new) => (old.inset != new.inset || old.transform != new.transform).then_some(Hit::Slow),
        _ => Some(if front(new) && seen(new) { Hit::Fast } else { Hit::Slow }),
    }
}

impl Page {
    /// Rules or a site to take away in the next flush, with its sheets.
    pub(crate) fn overlay_rules_changed(&mut self) -> bool {
        self.standing.as_mut().is_some_and(|s| std::mem::take(&mut s.changed))
    }

    /// The sheets of the user's rules: one for the document and the same in
    /// every shadow tree, which a selector does not reach from outside.
    pub(crate) fn push_overlay_sheets(&mut self) {
        let Some(standing) = self.standing.as_mut() else { return };
        let selectors = standing.selectors();
        standing.sheet = (!selectors.is_empty()).then(|| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            ("user hides", &selectors).hash(&mut h);
            let mut sheet = rabbithole_css::user_hides(&selectors);
            sheet.source_id = h.finish() | 1;
            sheet
        });
        let Some(sheet) = standing.sheet.clone() else { return };
        let mut roots: Vec<NodeId> = self.doc.shadow_roots.values().copied().collect();
        roots.sort_unstable();
        if !roots.is_empty() {
            let source_id = sheet.source_id.rotate_left(17) | 1;
            self.sheets.push(Stylesheet { shadow_scopes: roots, shadow_places: Vec::new(), source_id, ..sheet.clone() });
        }
        self.sheets.push(sheet);
    }

    /// The styles of these elements are new.
    pub(crate) fn overlays_restyled<'a>(&mut self, changes: impl Iterator<Item = (NodeId, Option<&'a ComputedStyle>, Option<&'a ComputedStyle>)>) {
        let mut hit = None;
        let mut stopped = Vec::new();
        for (n, old, new) in changes {
            if hit != Some(Hit::Fast) { hit = hit.max(style_hit(&self.doc, n, old, new)); }
            if old.is_some_and(|s| matches!(s.overflow_y, Overflow::Auto | Overflow::Scroll))
                && new.is_some_and(|s| matches!(s.overflow_y, Overflow::Hidden | Overflow::Clip)) { stopped.push(n); }
        }
        if let Some(s) = self.standing.as_mut().filter(|_| !stopped.is_empty()) {
            s.stopped.retain(|n| !stopped.contains(n) && self.doc.is_connected(*n));
            s.stopped.extend(stopped);
            let over = s.stopped.len().saturating_sub(STOPPED);
            s.stopped.drain(..over);
        }
        if let Some(hit) = hit { self.overlay_hit(hit); }
    }

    pub(crate) fn overlay_hit(&mut self, hit: Hit) {
        if let Some(s) = self.standing.as_mut().filter(|s| !s.paused) { s.watch.hit(hit, Instant::now()); }
    }

    /// When [`Engine::look_for_overlays`] has something to do.
    pub fn overlay_look_due(&self) -> Option<Instant> {
        self.standing.as_ref()?.watch.due.filter(|_| self.pointer.touch.is_idle())
    }

    /// Listeners that stop the scroll can come without a change of style: they
    /// are looked at as such a change is, unless a finger is down (those of a
    /// drag go with it).
    pub fn note_overlay_listeners(&mut self) {
        if !self.overlays_freed() || !self.pointer.touch.is_idle() { return; }
        let Some(host) = self.script.host.as_ref() else { return };
        let Some(s) = self.standing.as_mut().filter(|s| !s.paused) else { return };
        let now = host.listener_revision();
        if s.listeners.replace(now) != Some(now) { s.watch.hit(Hit::Slow, Instant::now()); }
    }

    /// The user pressed something: what opens now may be what was asked for,
    /// here or in a frame.
    pub(crate) fn overlays_pressed(&mut self, on: NodeId) {
        fn note(page: &mut Page, on: Option<NodeId>, now: Instant) {
            if let Some(s) = page.standing.as_mut() { (s.pressed, s.pressed_on) = (Some(now), on); }
            for child in page.frames.children.iter_mut().filter_map(|c| c.page.as_deref_mut()) { note(child, None, now); }
        }
        if self.standing.is_some() || self.overlay_host.is_some() { note(self, Some(on), Instant::now()); }
    }

    /// Did this box scroll until the page kept it from that?
    pub(super) fn scrolled_before(&self, n: NodeId) -> bool {
        self.standing.as_ref().is_some_and(|s| s.stopped.contains(&n))
    }

    /// Do rules hide something in a frame here?
    pub(super) fn ruled_in_frames(&self) -> bool {
        self.overlay_host.is_some() && self.frames.children.iter().filter_map(|c| c.page.as_deref()).any(|p| p.ruled() || p.ruled_in_frames())
    }

    /// The host whose rules reach the frames of this document.
    pub(crate) fn overlay_host_for_frames(&self) -> Option<String> {
        self.overlay_host.clone().filter(|_| !self.standing.as_ref().is_some_and(|s| s.paused))
    }

    pub(super) fn overlays_pressed_on(&self) -> Option<NodeId> {
        self.standing.as_ref()?.pressed_on
    }

    /// Do rules hide something here?
    pub(super) fn ruled(&self) -> bool {
        self.standing.as_ref().is_some_and(|s| !s.paused && s.ruled.iter().any(|(&n, &seen)| seen && self.doc.is_connected(n) && self.doc.browser_mark(n) != Some(BrowserMark::Keep)))
    }

    pub(super) fn standing_site(&self) -> Option<&Site> {
        self.standing.as_ref().filter(|s| !s.paused)?.site.as_deref()
    }

    /// The user asked something of this page: from here on it is watched.
    pub(super) fn watch_overlays(&mut self) {
        let s = self.standing.get_or_insert_with(|| Box::new(Standing::new(None)));
        s.changed |= std::mem::take(&mut s.paused) && !s.selectors().is_empty();
    }

    pub(super) fn pause_overlays(&mut self) {
        let Some(s) = self.standing.as_mut() else { return };
        s.changed |= !s.selectors().is_empty();
        s.paused = true;
        s.watch = Watch::default();
        s.session.clear();
        s.ruled.clear();
    }

    /// What was hidden came back: from now on by a rule, if one can be made.
    pub(super) fn add_session_rules(&mut self, rules: Vec<String>) {
        let Some(s) = self.standing.as_mut() else { return };
        for rule in rules {
            if s.session.len() < SESSION_RULES && !s.session.contains(&rule) {
                s.session.push(rule);
                s.changed = true;
            }
        }
    }
}

impl Engine {
    /// What the user keeps for a document, and the host it is kept for. In a
    /// frame only what is hidden by rules, and only while every document from
    /// it to the top is of the same site: `parent` is the host of the one it
    /// is in. One with an opaque origin has none.
    fn overlay_site_of(&self, page: &Page, parent: Option<String>) -> (Option<String>, Option<Arc<Site>>) {
        let sites = &self.loader.overlay_sites;
        if sites.0.is_empty() || self.embedded || self.has_remote_parent() { return (None, None); }
        if page.frame_depth == 0 {
            let site = page.url.is_http().then(|| sites.of(&page.url.host)).flatten();
            return (site.is_some().then(|| page.url.host.clone()), site);
        }
        let Some(parent) = parent else { return (None, None) };
        let host = rabbithole_net::Url::parse(&crate::frames::page_origin(page)).filter(|u| u.is_http()).map(|u| u.host)
            .filter(|h| rabbithole_net::site_of(h) == rabbithole_net::site_of(&parent));
        let site = host.as_ref().and_then(|h| sites.of(h)).filter(|s| !s.hide.is_empty())
            .map(|s| Arc::new(Site { hide: s.hide.clone(), ..Site::default() }));
        (host, site)
    }

    /// The sites the user chose are others: this page follows.
    pub fn overlay_sites_changed(&self, page: &mut Page) {
        if page.frame_depth > 0 { return; }
        let (host, site) = self.overlay_site_of(page, None);
        page.overlay_host = host;
        if page.standing.as_ref().and_then(|s| s.site.as_ref()) != site.as_ref() {
            match page.standing.as_mut() {
                Some(s) => {
                    s.changed = true;
                    s.paused &= site.is_none();
                    s.site = site;
                }
                None => page.standing = Some(Box::new(Standing::new(site))),
            }
            page.overlay_hit(Hit::Fast);
            self.restyle(page);
        }
        self.overlay_frames_follow(page);
    }

    /// The frames of a page get the rules that hold in them now. True: one is
    /// to be painted again.
    pub(super) fn overlay_frames_follow(&self, page: &mut Page) -> bool {
        let parent = page.overlay_host_for_frames();
        let mut any = false;
        for c in page.frames.children.iter_mut().filter(|c| !c.popup) {
            let Some(child) = c.page.as_deref_mut() else { continue };
            let (host, site) = self.overlay_site_of(child, parent.clone());
            // (Neither had it any, as in most pages.)
            if host.is_none() && child.overlay_host.is_none() { continue; }
            child.overlay_host = host;
            let mut new = child.standing.as_ref().and_then(|s| s.site.as_ref()) != site.as_ref();
            if new {
                if site.is_none() {
                    for mark in [BrowserMark::Keep, BrowserMark::Hide] {
                        for n in child.doc.browser_marked(mark) { child.doc.set_browser_mark(n, None); }
                    }
                }
                let s = child.standing.get_or_insert_with(|| Box::new(Standing::new(None)));
                (s.changed, s.site) = (true, site);
                s.ruled.clear();
                self.overlays_changed(child);
            }
            new |= self.overlay_frames_follow(child);
            c.dirty |= new;
            any |= new;
        }
        any
    }

    /// The same for a page that has no styles yet.
    pub(crate) fn set_overlay_site_of_new(&self, page: &mut Page) {
        let parent = page.overlay_host.take();
        let (host, site) = self.overlay_site_of(page, parent);
        page.overlay_host = host;
        let Some(site) = site else { return };
        page.standing = Some(Box::new(Standing::new(Some(site))));
        page.overlay_rules_changed();
        page.push_overlay_sheets();
    }

    /// The rules say what they hid in this flush. What the user needs, or
    /// just opened, is let through. True: the styles are to be flushed again.
    pub(crate) fn overlays_ruled(&self, page: &mut Page, hidden: Vec<UserHidden>, log: &MutationLog) -> bool {
        let Some(mut s) = page.standing.take() else { return false };
        let just_pressed = s.pressed.is_some_and(|at| at.elapsed() < PRESS);
        let mut look: Vec<NodeId> = Vec::new();
        let (mut new, mut marked) = (false, false);
        for UserHidden { node, shown } in hidden {
            let before = s.ruled.insert(node, shown);
            if before != Some(shown) { look.push(node); }
            new |= shown && before != Some(true);
            if shown && before != Some(true) && just_pressed && page.doc.browser_mark(node).is_none() && !page.was_taken_away(node) {
                page.doc.set_browser_mark(node, Some(BrowserMark::Keep));
                marked = true;
            }
        }
        // (A dialog may be filled when it is hidden already.)
        if !s.ruled.is_empty() {
            // (Too much changed to say what: all are looked at.)
            if log.overflow { look.extend(s.ruled.keys().copied()); }
            for m in &log.entries {
                let at = match m {
                    Mutation::Children { parent, .. } => *parent,
                    Mutation::Attr { node, .. } | Mutation::Node { node } => *node,
                    Mutation::Text { .. } => continue,
                };
                if let Some(root) = super::ancestors(&page.doc, at).find(|n| s.ruled.contains_key(n)) {
                    if !look.contains(&root) { look.push(root); }
                }
            }
            s.ruled.retain(|&n, _| page.doc.is_connected(n));
        }
        // An element that was taken away can be used again for something else.
        let gone: Vec<NodeId> = page.overlays.marked.iter().copied().filter(|&n| page.doc.hidden_by_browser(n)).collect();
        if !gone.is_empty() {
            let mut other: Vec<(NodeId, bool)> = if log.overflow { gone.iter().map(|&n| (n, false)).collect() } else { Vec::new() };
            for m in &log.entries {
                let (at, own) = match m {
                    Mutation::Children { parent, .. } => (*parent, true),
                    Mutation::Attr { node, .. } => (*node, gone.contains(node)),
                    _ => continue,
                };
                let Some(root) = super::ancestors(&page.doc, at).find(|n| gone.contains(n)) else { continue };
                match other.iter_mut().find(|o| o.0 == root) {
                    Some(o) => o.1 |= own,
                    None => other.push((root, own)),
                }
            }
            for (n, own) in other {
                // (After a press it may be a menu. If it is the same as before,
                // the next look knows it.)
                if own && just_pressed || asks_sign_in(page, n) || holds_typed(page, n) {
                    page.doc.set_browser_mark(n, None);
                    (new, marked) = (true, true);
                }
            }
        }
        for n in look {
            if page.doc.browser_mark(n) == Some(BrowserMark::Keep) || !page.doc.is_connected(n) { continue; }
            if asks_sign_in(page, n) || holds_typed(page, n) {
                marked = true;
                page.doc.set_browser_mark(n, Some(BrowserMark::Keep));
            } else if page.doc.top_layer.contains(&n) && !page.doc.hidden_by_browser(n) {
                // (As a modal it would still hold the page inert.)
                page.doc.set_browser_mark(n, Some(BrowserMark::Hide));
                page.note_hidden_by_rule(n);
                marked = true;
            }
        }
        if new { s.watch.hit(Hit::Fast, Instant::now()); }
        page.standing = Some(s);
        marked
    }

    /// Look for what came over the page since the user asked, or on a site
    /// the user chose, if it is time to. None: it was not, or nothing is new.
    pub fn look_for_overlays(&self, page: &mut Page, now: Instant) -> Option<Removed> {
        // (A finger that is down may be dragging something.)
        if !page.pointer.touch.is_idle() || !page.standing.as_mut()?.watch.take(now) { return None; }
        let by = if page.standing_site().is_some() { By::Site } else { By::Again };
        let done = self.clear_page(page, by);
        let something = done.hidden > 0 || done.freed;
        if !page.overlays_state().videos_alone && page.ruled() { self.tell_videos(page, true); }
        if let Some(s) = page.standing.as_mut() { s.watch.found(something); }
        something.then_some(done)
    }

    /// Rules that would have done what was done to this page, for the user to
    /// keep: those of the elements that have a name to be known by, and not of
    /// what is to be asked about each time.
    pub fn overlay_rules(&self, page: &Page) -> Vec<String> {
        let hidden: Vec<NodeId> = page.overlays.marked.iter().copied().filter(|&n| page.doc.hidden_by_browser(n)).collect();
        let mut out: Vec<String> = Vec::new();
        for &n in hidden.iter().filter(|n| !page.overlays.once.contains(n)) {
            if let Some(rule) = selector::rule_for(page, n, &hidden).filter(|r| !out.contains(r)) { out.push(rule); }
        }
        if let Some(s) = page.standing.as_ref().filter(|_| page.overlays.once.is_empty()) { out.extend(s.session.iter().filter(|r| !out.contains(r)).cloned().collect::<Vec<_>>()); }
        out.truncate(super::MOST_RULES - 2);
        if page.overlays_freed() {
            out.push("+js(rh-unlock-scroll)".into());
            if page.script.host.as_ref().is_some_and(|h| h.has_demoted()) { out.push("+js(rh-ignore-touch)".into()); }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// Hits every `step`, for `secs`: when were the looks?
    fn looks(hit: Hit, step: Duration, secs: u64, finds: bool) -> Vec<Duration> {
        let (start, mut w, mut out) = (Instant::now(), Watch::default(), Vec::new());
        let mut at = Duration::ZERO;
        while at < Duration::from_secs(secs) {
            if w.take(start + at) {
                out.push(at);
                w.found(finds);
            }
            w.hit(hit, start + at);
            at += step;
        }
        out
    }

    #[test]
    fn a_hit_is_looked_at_soon_and_the_rest_wait_longer_each_time() {
        assert_eq!(looks(Hit::Fast, MS(50), 1, false)[0], MS(100));
        let empty = looks(Hit::Fast, MS(50), 60, false);
        assert!(empty.windows(2).skip(6).all(|w| w[1] - w[0] >= Duration::from_secs(4)) && (10..=20).contains(&empty.len()), "{empty:?}");
        // A feed whose posts have badges is looked at a few times a minute.
        let hour = looks(Hit::Slow, MS(200), 3600, false);
        assert!(hour.iter().filter(|t| **t > Duration::from_secs(600)).count() <= 50 * 4, "{}", hour.len());
    }

    #[test]
    fn a_page_that_puts_it_back_without_end_does_not_get_more_looks() {
        let all = looks(Hit::Fast, MS(50), 600, true);
        for minute in 0..10 {
            let n = all.iter().filter(|t| t.as_secs() / 60 == minute).count();
            assert!(n <= Watch::PER_MINUTE as usize + 1, "{n} in minute {minute}");
        }
    }

    #[test]
    fn without_a_hit_there_is_nothing_to_wait_for() {
        let (now, mut w) = (Instant::now(), Watch::default());
        assert!(w.due.is_none() && !w.take(now));
        w.hit(Hit::Slow, now);
        assert!(w.take(now + MS(100)) && w.due.is_none() && !w.take(now + MS(9999)));
    }
}
