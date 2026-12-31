//! Auto-wait: run the page until it is settled — no pending network
//! (documents, scripts, API calls; images, fonts and long-lived streams
//! excluded), no timer due soon, and the DOM not changing — with a cap.
//! When the cap is hit, say what was still pending.

use rabbithole_engine::net::Request;
use std::time::{Duration, Instant};

use rabbithole_engine::net::{Destination, NetLog, Url};
use rabbithole_engine::scripting::{Dialog, PendingNavigation};
use rabbithole_engine::{Engine, Page};

/// Timers due further away than this do not delay "settled".
pub const TIMER_HORIZON_MS: f64 = 600.0;
/// With only timers left, stop after the DOM has not changed for this long.
pub const QUIET_MS: u64 = 400;

/// What happened while settling.
#[derive(Debug, Default)]
pub struct Settled {
    pub navigation: Option<PendingNavigation>,
    pub new_windows: Vec<Request>,
    pub dialogs: Vec<Dialog>,
    /// The DOM changed (restyle happened) at least once.
    pub changed: bool,
    /// Cap reached: description of what was still pending.
    pub pending: Option<String>,
    pub elapsed: Duration,
}

impl Settled {
    fn merge(&mut self, o: rabbithole_engine::ScriptOutcome) {
        if o.navigation.is_some() && self.navigation.is_none() {
            self.navigation = o.navigation;
        }
        self.new_windows.extend(o.new_windows);
        self.dialogs.extend(o.dialogs);
        let _ = o.relayout;
    }
}

/// Cheap signature of the document content (structure and text).
pub fn dom_signature(page: &Page) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let doc = &page.doc;
    for n in doc.descendants(rabbithole_engine::dom::Document::ROOT) {
        n.hash(&mut h);
        if let Some(t) = doc.text(n) {
            t.hash(&mut h);
        } else if let Some(el) = doc.element(n) {
            for (k, v) in &el.attrs {
                if matches!(k.as_str(), "value" | "checked" | "disabled" | "hidden" | "aria-expanded" | "aria-selected" | "aria-checked" | "aria-pressed" | "aria-activedescendant" | "open" | "selected") {
                    k.hash(&mut h);
                    v.hash(&mut h);
                }
            }
        }
    }
    h.finish()
}

fn short_url(u: &str) -> String {
    match Url::parse(u) {
        Some(p) => {
            let mut s = p.path.clone();
            if let Some(q) = &p.query {
                s.push('?');
                s.push_str(q);
            }
            if s.chars().count() > 80 {
                s = s.chars().take(79).collect::<String>() + "…";
            }
            s
        }
        None => u.to_string(),
    }
}

/// Requests that block "settled" (not images/fonts, not long-lived, not
/// beacons, whose answer cannot change the page).
fn blocking(log: &NetLog) -> Vec<(String, Duration)> {
    log.in_flight()
        .into_iter()
        .filter(|e| !e.beacon && !matches!(e.dest, Destination::Image | Destination::Font))
        .map(|e| (format!("{} {}", e.method, short_url(&e.url)), e.started.elapsed()))
        .collect()
}

/// Run timers/microtasks/network completions until settled or `cap`.
pub fn settle(engine: &Engine, page: &mut Page, log: Option<&NetLog>, cap: Duration) -> Settled {
    settle_with_quiet_period(engine, page, log, cap, Duration::from_millis(QUIET_MS))
}

// The public path retains its fixed quiet period. Unit regressions use zero
// here to reach an already-quiet state without sleeps or racing wall clocks.
fn settle_with_quiet_period(engine: &Engine, page: &mut Page, log: Option<&NetLog>, cap: Duration, quiet_period: Duration) -> Settled {
    let start = Instant::now();
    let mut s = Settled::default();
    // Side effects already queued on the page (from loading or the action).
    if let Some(n) = page.script.pending_navigation.take() {
        s.navigation = Some(n);
        s.elapsed = start.elapsed();
        return s;
    }
    s.new_windows.extend(std::mem::take(&mut page.script.new_windows));
    s.dialogs.extend(std::mem::take(&mut page.script.dialogs));
    let mut last_change = Instant::now();
    let mut sig = dom_signature(page);
    loop {
        let now = Instant::now();
        let net = log.map(blocking).unwrap_or_default();
        let now_ms = engine.start.elapsed().as_secs_f64() * 1000.0;
        let due = page.next_script_due();
        let timer_soon = due.map(|d| d - now_ms <= TIMER_HORIZON_MS).unwrap_or(false);
        // The request log can finish before a child is built/installed by a
        // later tick. Those frame polls are load work, not a quiet animation.
        let frames_loading = page.frames_loading();
        if net.is_empty() && !timer_soon && !frames_loading {
            break;
        }
        // Only timers left (polling, animations): settled once quiet.
        if net.is_empty() && !frames_loading && now.duration_since(last_change) >= quiet_period && now.duration_since(start) >= quiet_period {
            break;
        }
        if now.duration_since(start) >= cap {
            let mut what: Vec<String> = net.iter().map(|(r, d)| format!("{r} ({:.1} s)", d.as_secs_f32())).collect();
            if frames_loading {
                what.push("frame documents still loading".into());
            }
            if what.is_empty() && timer_soon {
                what.push("timers that keep changing the page (animation or polling)".into());
            }
            s.pending = Some(what.join(", "));
            break;
        }
        // Sleep until the next timer (or a short poll for the network).
        let wait_ms = match due {
            Some(d) if d > now_ms => (d - now_ms).min(if net.is_empty() { TIMER_HORIZON_MS } else { 20.0 }),
            Some(_) => 0.0,
            None => 20.0,
        };
        let remaining = cap.saturating_sub(now.duration_since(start));
        let wait = Duration::from_micros((wait_ms * 1000.0) as u64).min(remaining);
        if !wait.is_zero() {
            // Idle: give freed memory back to the OS when enough piled up.
            rabbithole_js::alloc::pool_return_tick(|_, _| {});
            std::thread::sleep(wait);
        }
        let out = engine.tick(page);
        if out.relayout {
            let s2 = dom_signature(page);
            if s2 != sig {
                sig = s2;
                last_change = Instant::now();
                s.changed = true;
            }
        }
        s.merge(out);
        if s.navigation.is_some() {
            break;
        }
    }
    s.elapsed = start.elapsed();
    s
}

/// An explicit condition is distinct from auto-settle: distant timers and quiet
/// pages remain eligible until the condition or the caller's deadline.
#[derive(Debug)]
pub struct Observation {
    pub matched: bool,
    /// The condition held before anything was waited for.
    pub at_once: bool,
    pub elapsed: Duration,
    pub pending: String,
    pub interrupted: Option<String>,
    pub reports: Vec<String>,
}

/// Describe real work at the deadline, including timers beyond auto-settle's
/// horizon. One tab shares a network log; report requests only once.
pub(crate) fn pending(agent: &crate::browser::Agent, ti: usize) -> Option<String> {
    let tab = &agent.tabs[ti];
    let mut what: Vec<_> = blocking(&tab.netlog).into_iter()
        .map(|(request, elapsed)| format!("{} ({:.1} s)", crate::ax::esc(&request), elapsed.as_secs_f32()))
        .collect();
    let now_ms = agent.engine.start.elapsed().as_secs_f64() * 1000.0;
    for (frame, f) in tab.frames.iter().enumerate() {
        if let Some(due) = f.page.next_script_due() {
            what.push(format!("timer in {:.0} ms (frame {frame})", (due - now_ms).max(0.0)));
        }
        if let Some(navigation) = &f.page.script.pending_navigation {
            what.push(format!("navigation to {} (frame {frame})", crate::ax::esc(&short_url(&navigation.request.url.to_string()))));
        }
    }
    if what.is_empty() { None } else { Some(what.join(", ")) }
}

/// Observe a tab, pumping the engine's bounded task path rather than evaluating
/// JS or sleeping until a guessed quiet period. Page-requested navigation uses
/// the normal navigation/ref path. The deadline bounds observation and JS
/// pumping, not synchronous navigation I/O; it is never reset after navigation.
pub fn until(agent: &mut crate::browser::Agent, ti: usize, timeout: Duration, condition: impl FnMut(&mut crate::browser::Agent) -> bool) -> Observation {
    agent.without_auto_settle(|agent| observe(agent, ti, timeout, condition))
}

fn observe(agent: &mut crate::browser::Agent, ti: usize, timeout: Duration, mut condition: impl FnMut(&mut crate::browser::Agent) -> bool) -> Observation {
    let start = Instant::now();
    let deadline = start + timeout;
    let mut matched = condition(agent);
    let at_once = matched;
    let mut interrupted = None;
    let mut reports = Vec::new();
    while !matched && Instant::now() < deadline {
        agent.prepare(ti);
        let mut navigated = false;
        for frame in 0..usize::from(!agent.tabs[ti].frames.is_empty()) {
            if Instant::now() >= deadline { break; }
            let (result, mut outcome) = {
                let page = &mut agent.tabs[ti].frames[0];
                if let Some(navigation) = page.script.pending_navigation.take() {
                    (Ok(()), rabbithole_engine::ScriptOutcome { navigation: Some(navigation), ..Default::default() })
                } else {
                    agent.engine.observe_page_tasks(page, deadline)
                }
            };
            // Side effects must be delivered once, even when a callback times
            // out or a later frame replaces the tab's frame collection.
            let effects = Settled {
                new_windows: std::mem::take(&mut outcome.new_windows),
                dialogs: std::mem::take(&mut outcome.dialogs),
                ..Settled::default()
            };
            agent.collect_events(ti, &effects);
            if outcome.navigation.is_some() {
                match agent.finish_action(ti, frame, Vec::new(), outcome, None, "While waiting", None) {
                    Ok(report) => reports.push(report),
                    Err(error) => interrupted = Some(error),
                }
                navigated = true;
                break;
            }
            if let Err(error) = result {
                if Instant::now() < deadline { interrupted = Some(format!("page task stopped: {}", crate::ax::esc(&error))); }
                break;
            }
        }
        agent.load_frames(ti);
        agent.drain_all_consoles(ti);
        // Check before deciding timeout: a callback can satisfy the condition
        // on its final allowed tick. Do not discard those completed effects.
        matched = condition(agent);
        if matched || interrupted.is_some() || Instant::now() >= deadline { break; }
        if navigated { continue; }
        let now_ms = agent.engine.start.elapsed().as_secs_f64() * 1000.0;
        let delay = agent.tabs[ti].frames.iter().filter_map(|f| f.page.next_script_due())
            .map(|due| Duration::from_secs_f64(((due - now_ms).max(0.0) / 1000.0).min(0.01)))
            .min().unwrap_or(Duration::from_millis(10));
        rabbithole_js::alloc::pool_return_tick(|_, _| {});
        std::thread::sleep(delay.min(deadline.saturating_duration_since(Instant::now())));
    }
    Observation { matched, at_once, elapsed: start.elapsed(), pending: pending(agent, ti).unwrap_or_else(|| "no pending timers or requests".into()), interrupted, reports }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rabbithole_engine::Viewport;

    fn pending_frame_page(engine: &mut Engine) -> Page {
        // No network is needed: srcdoc still crosses the normal asynchronous
        // loader/installation seam, including a nested document. Its completed
        // receiver cannot install a Page until the engine is ticked.
        let html = r#"<!doctype html><title>Frames settle</title>
            <iframe srcdoc='<p>LEFT</p>'></iframe>
            <iframe srcdoc='<iframe srcdoc="&lt;p&gt;NESTED&lt;/p&gt;"></iframe>'></iframe>
            <iframe srcdoc='<p>RIGHT</p>'></iframe>"#;
        let page = engine.load_html(html, Url::parse("about:blank").unwrap(), Viewport { width: 800.0, height: 600.0 });
        assert_eq!(page.frames.children.len(), 3);
        assert!(page.frames_loading());
        assert!(page.frames.children.iter().all(|child| child.page.is_none()), "fixture must start before frame installation");
        page
    }

    #[test]
    fn quiet_root_without_network_waits_for_pending_frame_installations() {
        let mut engine = Engine::new_bundled_fonts_only();
        let mut page = pending_frame_page(&mut engine);
        let root_before = dom_signature(&page);
        // An eligible quiet exit used to return before the first tick, since
        // only the root DOM signature is observed. All real child documents
        // must finish within the existing cap instead.
        let settled = settle_with_quiet_period(&engine, &mut page, None, Duration::from_secs(3), Duration::ZERO);
        assert!(settled.pending.is_none(), "{:?}", settled.pending);
        assert!(!page.frames_loading());
        let mut documents = Vec::new();
        page.for_each_frame_page(&mut |child| documents.push(child.doc.text_content(rabbithole_engine::dom::Document::ROOT)));
        assert_eq!(documents.len(), 5, "root, three children and a grandchild must all be installed");
        for word in ["LEFT", "NESTED", "RIGHT"] {
            assert!(documents.iter().any(|document| document.contains(word)), "missing {word}: {documents:?}");
        }
        assert_eq!(dom_signature(&page), root_before, "child installation does not require a root DOM mutation");
    }

    #[test]
    fn pending_frame_deadline_reports_load_work_without_a_timer_only_success() {
        let mut engine = Engine::new_bundled_fonts_only();
        let mut page = pending_frame_page(&mut engine);
        let settled = settle_with_quiet_period(&engine, &mut page, None, Duration::ZERO, Duration::ZERO);
        let pending = settled.pending.as_deref().expect("an expired cap cannot declare pending frames settled");
        assert!(pending.contains("frame documents still loading"), "{pending}");
        assert!(!pending.contains("animation or polling"), "a frame installation is not an animation: {pending}");
        assert!(page.frames_loading(), "the deadline must not drain work after it expires");
        assert!(page.frames.children.iter().all(|child| child.page.is_none()));
    }

    #[test]
    fn waits_for_short_timers_but_not_long_ones() {
        let mut engine = Engine::new_bundled_fonts_only();
        let html = "<p id=a>x</p><script>setTimeout(function(){document.getElementById('a').textContent='late'},120);setTimeout(function(){document.getElementById('a').textContent='never'},60000);</script>";
        let mut page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
        let s = settle(&engine, &mut page, None, Duration::from_secs(3));
        assert!(s.pending.is_none(), "{:?}", s.pending);
        assert!(s.elapsed < Duration::from_secs(2));
        assert!(page.doc.text_content(rabbithole_engine::dom::Document::ROOT).contains("late"));
    }

    #[test]
    fn interval_animation_settles_when_quiet_or_reports_pending() {
        let mut engine = Engine::new_bundled_fonts_only();
        let html = "<p id=a>0</p><script>var n=0;setInterval(function(){document.getElementById('a').textContent=String(++n)},30);</script>";
        let mut page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
        let s = settle(&engine, &mut page, None, Duration::from_millis(700));
        assert!(s.pending.as_deref().unwrap_or("").contains("timers"), "{:?}", s.pending);
    }
}
