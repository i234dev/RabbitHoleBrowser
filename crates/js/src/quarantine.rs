//! Test mode of the collector (`RH_GC_QUARANTINE`): the numbers of freed
//! objects are held back for a while instead of being given again at once, and
//! every reference to one that turns up is reported with its place.
//!
//! Only in builds with the feature `gc-detector`. There, nothing here runs
//! unless the variable is set; the program then goes on as
//! usual, but for the order in which table slots are used again.

use super::*;
use std::backtrace::Backtrace;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};

/// Numbers held back unless the variable says how many.
const DEFAULT_LIMIT: usize = 65_536;

/// Reports that a realm writes at most.
const MAX_REPORTS: usize = 400;

/// How a reference to a freed object was met.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Met {
    /// It was used ([`Heap::get`], [`Heap::get_mut`]).
    Used,
    /// It was looked up, with the answer that it is gone ([`Heap::try_get`]).
    LookedUp,
    /// A root of a collection.
    Root,
    /// An object that stays alive refers to it.
    Held,
}

/// Where a cycle started.
struct Origin {
    script: String,
    native: Rc<Backtrace>,
}

/// Backtraces by the code addresses on the stack: to walk the stack takes far
/// longer than a small collection (and is done by one thread at a time), and
/// under `RH_GC_STRESS` the same places start thousands.
#[derive(Default)]
struct Traces {
    known: HashMap<u64, Rc<Backtrace>>,
    top: Option<usize>,
}

impl Traces {
    /// How much of the stack tells two places apart.
    const NEAR: usize = 128 << 10;

    /// Bytes of stack beyond which the place is not taken: a recursion without end.
    const DEEP: usize = 1 << 20;

    #[inline(never)]
    fn here(&mut self) -> Rc<Backtrace> {
        let at = crate::stack::current_sp().next_multiple_of(8);
        let top = *self.top.get_or_insert_with(|| crate::stack::thread_stack_bounds().map_or(0, |(_, high)| high));
        if top <= at {
            return Rc::new(Backtrace::force_capture());
        }
        if top - at > Self::DEEP {
            // (Thousands of frames in each of thousands of cycles fill the memory; a report
            // still has the script's place and where the object was met.)
            return self.known.entry(0).or_insert_with(|| Rc::new(Backtrace::disabled())).clone();
        }
        let code = Traces::here as fn(&mut Traces) -> Rc<Backtrace> as usize;
        let mut hash = 0u64;
        for i in 0..(top - at).min(Self::NEAR) / 8 {
            // SAFETY: aligned, between this frame and the top of this thread's stack.
            let word = unsafe { std::ptr::read_volatile((at + 8 * i) as *const usize) };
            if word.abs_diff(code) < 64 << 20 {
                hash = (hash.rotate_left(5) ^ word as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
            }
        }
        if self.known.len() > 4096 {
            self.known.clear();
        }
        self.known.entry(hash).or_insert_with(|| Rc::new(Backtrace::force_capture())).clone()
    }
}

struct Freed {
    what: String,
    cycle: Rc<Origin>,
}

pub(crate) struct Quarantine {
    limit: usize,
    /// Numbers held back, oldest first.
    held: VecDeque<u32>,
    freed: HashMap<u32, Freed>,
    /// The cycle that runs, or ran last.
    cycle: Rc<Origin>,
    /// Position of the running script, set before a cycle starts.
    script: String,
    traces: Traces,
    /// What was reported already.
    seen: RefCell<HashSet<(u32, Met)>>,
    reports: Cell<usize>,
}

rabbithole_tls::thread_local! {
    /// The heaps of this thread that run in the mode. (What stops the program at a
    /// freed object has only its number: on a hot path nothing else is at hand.)
    static HERE: RefCell<Vec<Weak<RefCell<Quarantine>>>> = const { RefCell::new(Vec::new()) };
}

/// Object `id` is used, and is gone.
pub(super) fn used(id: ObjectId) {
    let all: Vec<Rc<RefCell<Quarantine>>> = HERE.try_with(|here| here.borrow().iter().filter_map(Weak::upgrade).collect()).unwrap_or_default();
    let all: Vec<_> = all.iter().filter_map(|q| q.try_borrow().ok()).collect();
    if let Some(q) = all.iter().find(|q| q.freed.contains_key(&id.0)).or(all.last()) {
        q.report(id.0, Met::Used, "");
    }
}

impl Quarantine {
    /// The mode `value` (of `RH_GC_QUARANTINE`) asks for: a number of slots, or
    /// `all`; `0` is off.
    pub(crate) fn from_setting(value: Option<&str>) -> Option<Rc<RefCell<Quarantine>>> {
        let limit = match value? {
            "0" => return None,
            "all" => usize::MAX,
            n => n.parse().unwrap_or(DEFAULT_LIMIT),
        };
        let q = Rc::new(RefCell::new(Quarantine {
            limit,
            held: VecDeque::new(),
            freed: HashMap::new(),
            cycle: Rc::new(Origin { script: String::new(), native: Rc::new(Backtrace::disabled()) }),
            script: String::new(),
            traces: Traces::default(),
            seen: RefCell::default(),
            reports: Cell::new(0),
        }));
        let _ = HERE.try_with(|here| {
            let mut here = here.borrow_mut();
            here.retain(|q| q.strong_count() > 0);
            here.push(Rc::downgrade(&q));
        });
        Some(q)
    }

    /// The sweep frees slot `i`, which held `o`.
    pub(super) fn note_freed(&mut self, i: u32, o: &Object) {
        let keys: Vec<String> = o.props.iter().take(4).map(|(k, _)| format!("{k:?}")).collect();
        let what = format!("{} {} {{{}}}", o.kind.name(), o.class_name().unwrap_or(""), keys.join(", "));
        self.freed.insert(i, Freed { what, cycle: self.cycle.clone() });
    }

    /// Take the slots a sweep freed; `swept` is left with those to give again.
    pub(super) fn exchange(&mut self, swept: &mut Vec<u32>) {
        self.held.extend(swept.drain(..));
        while self.held.len() > self.limit {
            let i = self.held.pop_front().unwrap();
            self.freed.remove(&i);
            if !self.seen.get_mut().is_empty() {
                self.seen.get_mut().retain(|(id, _)| *id != i);
            }
            swept.push(i);
        }
        swept.sort_unstable();
    }

    fn report(&self, id: u32, met: Met, holder: &str) {
        if !self.seen.borrow_mut().insert((id, met)) || self.reports.get() >= MAX_REPORTS {
            return;
        }
        self.reports.set(self.reports.get() + 1);
        let now = Backtrace::force_capture().to_string();
        let (what, cycle) = match self.freed.get(&id) {
            Some(f) => (f.what.as_str(), &f.cycle),
            None => ("(freed earlier, or never made)", &self.cycle),
        };
        let native = cycle.native.to_string();
        let thread = std::thread::current();
        let mut text = format!(
            "=== gc-report {met:?} #{id} {what}{holder}\nin: {}\nplace: {}\nmet at: {}\n",
            thread.name().unwrap_or("?"),
            places(&native).join(" < "),
            places(&now).join(" < ")
        );
        text.push_str(&format!("script when the cycle started: {}\n--- cycle started\n{native}--- met\n{now}\n", cycle.script));
        write_report(&text);
    }
}

/// Write one report at the end of the file `RH_GC_REPORT` names, or its first
/// lines to stderr.
fn write_report(text: &str) {
    use std::io::Write;
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let file = std::env::var_os("RH_GC_REPORT").and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    match file {
        Some(mut f) => {
            let _ = f.write_all(text.as_bytes());
        }
        None => {
            for line in text.lines().take(4) {
                eprintln!("{line}");
            }
        }
    }
}

/// The engine's functions of a backtrace, innermost first, without those of the
/// collector itself: `function (file:line)`.
fn places(trace: &str) -> Vec<String> {
    const COLLECTOR: [&str; 17] = [
        "start_cycle", "collect", "get", "get_mut", "try_get", "freed_object", "finish_cycle", "mark_step", "gc", "gc_slice", "maybe_gc", "gc_pace", "safepoint",
        "entry_tick", "test_collect_here", "looked_up", "used",
    ];
    let mut out: Vec<String> = Vec::new();
    let mut name = "";
    for line in trace.lines() {
        let line = line.trim();
        let Some(at) = line.strip_prefix("at ") else {
            name = line.split_once(": ").map_or("", |(_, name)| name);
            continue;
        };
        // (By the file: the names of inlined functions have no crate.)
        let at = at.replace('\\', "/");
        if name.is_empty() || at.contains("/rustc/") || at.contains("/.cargo/") || at.contains("/library/") || at.contains("quarantine.rs") || out.len() >= 40 {
            continue;
        }
        let short = name.split("::<").next().unwrap_or(name).split("::{").next().unwrap_or(name);
        let short = short.rsplit("::").next().unwrap_or(short).trim_end_matches('>');
        if out.is_empty() && COLLECTOR.contains(&short) {
            continue;
        }
        let file = at.rsplit('/').next().unwrap_or(&at);
        out.push(format!("{short} ({})", file.rsplit_once(':').map_or(file, |(f, _)| f)));
    }
    out
}

impl Heap {
    /// Turn the mode on or off (before the first collection).
    pub(crate) fn set_quarantine(&mut self, q: Option<Rc<RefCell<Quarantine>>>) {
        self.quarantine = q;
    }

    pub(crate) fn has_quarantine(&self) -> bool {
        self.quarantine.is_some()
    }

    /// Where the running script is, for the reports of the next cycle.
    pub(crate) fn note_script(&mut self, at: String) {
        if let Some(q) = &self.quarantine {
            q.borrow_mut().script = at;
        }
    }

    /// Slots held back now.
    pub(super) fn quarantined(&self) -> usize {
        self.quarantine.as_ref().map_or(0, |q| q.borrow().held.len())
    }

    /// Object `id` was looked up, and is gone.
    #[cold]
    #[inline(never)]
    pub(super) fn looked_up(&self, id: ObjectId) {
        if let Some(q) = &self.quarantine {
            q.borrow().report(id.0, Met::LookedUp, "");
        }
    }

    /// A cycle starts: note where, mark the slots held back as empty, and look
    /// at the roots.
    #[cold]
    pub(super) fn quarantine_start(&mut self, roots: &[ObjectId]) {
        let Heap { quarantine: Some(q), marks, objects, .. } = self else { return };
        let q = &mut *q.borrow_mut();
        q.cycle = Rc::new(Origin { script: std::mem::take(&mut q.script), native: q.traces.here() });
        for &i in &q.held {
            marks[i as usize] = FREE;
        }
        for r in roots {
            if objects.get(r.0 as usize).is_none_or(Option::is_none) {
                q.report(r.0, Met::Root, "");
            }
        }
    }

    /// Marking is over: nothing that stays alive may refer to an empty slot, or
    /// to an object the sweep is about to free.
    #[cold]
    pub(super) fn quarantine_check(&mut self) {
        let Heap { quarantine: Some(q), marks, objects, .. } = self else { return };
        let mut q = q.borrow_mut();
        let mut met: Vec<(u32, usize)> = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            let Some(o) = o else { continue };
            if marks[i] == WHITE {
                continue;
            }
            visit_refs(o, &mut |id| {
                let at = id.0 as usize;
                if objects.get(at).is_none_or(Option::is_none) || marks.get(at) == Some(&WHITE) {
                    met.push((id.0, i));
                }
            });
        }
        for (id, holder) in met {
            // (Still there: the running cycle is the one that loses it.)
            if let Some(Some(o)) = objects.get(id as usize) {
                q.note_freed(id, o);
            }
            let by = objects[holder].as_ref().map_or("", |o| o.kind.name());
            q.report(id, Met::Held, &format!(", held by {by} #{holder}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heap(setting: &str) -> Heap {
        let mut h = Heap::new();
        h.set_quarantine(Quarantine::from_setting(Some(setting)));
        // (Counted, not written.)
        h.quarantine.as_ref().unwrap().borrow().reports.set(MAX_REPORTS);
        h
    }

    fn plain(h: &mut Heap) -> ObjectId {
        h.alloc(Object::new(None, ObjectKind::Ordinary))
    }

    fn seen(h: &Heap) -> Vec<(u32, Met)> {
        let mut v: Vec<_> = h.quarantine.as_ref().unwrap().borrow().seen.borrow().iter().copied().collect();
        v.sort_by_key(|(id, met)| (*id, *met as u8));
        v
    }

    #[test]
    fn a_freed_number_is_given_again_only_after_the_quarantine() {
        let mut h = heap("2");
        let keep = plain(&mut h);
        let dead: Vec<u32> = (0..3).map(|_| plain(&mut h).0).collect();
        assert_eq!(h.collect(&[keep]), 3);
        assert_eq!(h.quarantined(), 2);
        // The oldest beyond the limit is free again, and only that one.
        assert_eq!(plain(&mut h).0, dead[0]);
        let next = plain(&mut h).0;
        assert!(!dead.contains(&next));
        let used = h.len();
        h.shrink_slots();
        assert!(h.trim_pending() && h.len() == used);
        assert!(seen(&h).is_empty());
    }

    #[test]
    fn without_the_mode_numbers_are_given_again_at_once() {
        assert!(Quarantine::from_setting(None).is_none() && Quarantine::from_setting(Some("0")).is_none());
        let mut h = Heap::new();
        h.set_quarantine(None);
        let dead = plain(&mut h);
        h.collect(&[]);
        assert_eq!(plain(&mut h), dead);
    }

    #[test]
    fn references_to_a_freed_object_are_reported() {
        let mut h = heap("all");
        let (keep, looked, root, held) = (plain(&mut h), plain(&mut h), plain(&mut h), plain(&mut h));
        h.collect(&[keep]);
        assert!(seen(&h).is_empty());
        assert!(h.try_get_cached(looked).is_none());
        assert!(seen(&h).is_empty(), "a cache may name an object that is gone");
        assert!(h.try_get(looked).is_none());
        h.get_mut(keep).proto = Some(held);
        h.collect(&[keep, root]);
        assert_eq!(seen(&h), [(looked.0, Met::LookedUp), (root.0, Met::Root), (held.0, Met::Held)]);
    }

    #[test]
    fn an_object_about_to_be_freed_is_reported_when_one_that_stays_has_it() {
        let mut h = heap("all");
        let (keep, hidden) = (plain(&mut h), plain(&mut h));
        h.start_cycle(&[keep]);
        let new = plain(&mut h);
        h.get_mut(new).proto = Some(hidden);
        h.finish_cycle();
        assert_eq!(seen(&h), [(hidden.0, Met::Held)]);
    }

    #[test]
    fn places_leave_the_collector_and_other_crates_out() {
        let trace = "   0: looked_up\n             at ./src/quarantine.rs:3:4\n   1: <rabbithole_js::realm::Realm>::safepoint\n             at ./src/vm.rs:9:1\n   2: <rabbithole_js::realm::Realm>::private_set\n             at ./src/vm.rs:12:5\n   3: core::ops::call\n             at /rustc/0/library/core/src/ops.rs:1:1\n   4: dispatch::<u8>::{closure#0}\n             at .\\src\\events.rs:7:1\n";
        assert_eq!(places(trace), ["private_set (vm.rs:12)", "dispatch (events.rs:7)"]);
    }
}
