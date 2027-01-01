//! Several ECMAScript realms in one agent (`$262.createRealm`).
//!
//! A [`Realm`] is the agent: heap, stacks, job queue, symbol registry. Its
//! `intrinsics`, `global`, `global_lex` and RegExp fast-path state are those
//! of the *running* realm; other realms' wait in [`Realm::realms`] and are
//! swapped in when one of their functions runs. Every function knows its
//! realm (`FunctionCode::realm` for closures, `NativeFunction::realm` for
//! built-ins): the run loop switches when it continues a frame of another
//! realm, a native call switches around the call, and each entry from Rust
//! (`Realm::run`) restores the caller's realm. With a single realm nothing
//! is ever switched (every index is 0).

use crate::bytecode::FunctionCode;
use crate::heap::*;
use crate::interop::JsResult;
use crate::realm::{Intrinsics, Realm};
use crate::value::*;

/// The per-realm part of [`Realm`] while another realm is running.
pub struct RealmRecord {
    pub(crate) serial: u32,
    pub intrinsics: Intrinsics,
    pub global: ObjectId,
    pub global_lex: crate::ic::GlobalLex,
    pub(crate) regexp_pristine: Option<Box<crate::builtins::regexp::Pristine>>,
}

impl Intrinsics {
    /// The intrinsics kept in fields (the others are in `others`).
    pub fn fixed(&self) -> [ObjectId; 19] {
        [
            self.object_proto,
            self.function_proto,
            self.array_proto,
            self.string_proto,
            self.number_proto,
            self.boolean_proto,
            self.symbol_proto,
            self.bigint_proto,
            self.error_proto,
            self.iterator_proto,
            self.array_iterator_proto,
            self.generator_proto,
            self.async_generator_proto,
            self.promise_proto,
            self.promise_ctor,
            self.object_ctor,
            self.array_ctor,
            self.function_ctor,
            self.eval_fn,
        ]
    }

    /// Push every intrinsic (GC roots).
    pub fn trace(&self, out: &mut Vec<ObjectId>) {
        out.extend(self.fixed());
        out.extend(self.others.values().copied());
    }
}

impl RealmRecord {
    /// GC roots of a realm that is not running.
    pub(crate) fn trace(&self, out: &mut Vec<ObjectId>) {
        self.intrinsics.trace(out);
        out.push(self.global);
        for (v, _) in self.global_lex.values() {
            if let V::Object(o) = v.v() {
                out.push(o);
            }
        }
    }
}

impl Realm {
    /// Mark freshly compiled code (and the functions in it) as the running
    /// realm's. Copies of code cached on this thread can come from another
    /// agent, whose realm indices mean nothing here: a copy made in realm 1
    /// of a frame's agent and reused by an agent with one realm (0) must
    /// become realm 0's, or each call keeps switching to a realm that does
    /// not exist (and recurses until the stack overflows).
    #[inline]
    pub(crate) fn adopt_code(&self, code: &FunctionCode) {
        if code.realm.get() != self.current_realm {
            code.set_realm(self.current_realm);
        }
    }

    /// Number of realms in this agent.
    pub fn realm_count(&self) -> usize {
        self.realms.len().max(1)
    }

    /// Make realm `r` the running one.
    #[cold]
    #[inline(never)]
    pub fn switch_realm(&mut self, r: u16) {
        let cur = self.current_realm;
        if r == cur {
            return;
        }
        let Some(mut rec) = self.realms.get_mut(r as usize).and_then(Option::take) else {
            return;
        };
        std::mem::swap(&mut self.intrinsics, &mut rec.intrinsics);
        std::mem::swap(&mut self.global, &mut rec.global);
        std::mem::swap(&mut self.realm_serial, &mut rec.serial);
        std::mem::swap(&mut self.global_lex, &mut rec.global_lex);
        std::mem::swap(&mut self.regexp_pristine, &mut rec.regexp_pristine);
        self.realms[cur as usize] = Some(rec);
        self.current_realm = r;
        // A weak realm that runs while the collector marks is in use.
        self.heap.reach_realm(r);
        if let Some(hook) = self.on_realm_switch {
            hook(self);
        }
    }

    /// Native code of the running realm is about to run realm `r` and then comes
    /// back: until the list is cut to the length returned, a weak realm in it is
    /// kept as if it ran (the code has only its number).
    #[inline]
    pub fn leave_for_now(&mut self, r: u16) -> usize {
        let mark = self.left_realms.len();
        if r != self.current_realm {
            self.left_realms.push(self.current_realm);
        }
        mark
    }

    /// See [`Realm::leave_for_now`].
    #[inline]
    pub fn back_to_realm(&mut self, mark: usize) {
        self.left_realms.truncate(mark);
    }

    /// Create a new realm with its own intrinsics and global object
    /// (`$262.createRealm`); returns its index. The running realm does not
    /// change.
    pub fn create_realm(&mut self) -> u16 {
        if self.realms.is_empty() {
            self.realms.push(None);
        }
        // (A collected realm's index is reused: nothing refers to it.)
        let reuse = self.free_realms.pop();
        let id = reuse.unwrap_or(self.realms.len() as u16);
        let (intrinsics, global) = Self::bootstrap_intrinsics(&mut self.heap, id);
        // Reserve MAX as an unavailable identity if the counter is exhausted.
        self.last_realm_serial = self.last_realm_serial.saturating_add(1);
        let rec = Some(Box::new(RealmRecord { serial: self.last_realm_serial, intrinsics, global, global_lex: Default::default(), regexp_pristine: None }));
        match reuse {
            Some(r) => self.realms[r as usize] = rec,
            None => self.realms.push(rec),
        }
        let prev = self.current_realm;
        self.switch_realm(id);
        self.install_builtins();
        self.switch_realm(prev);
        id
    }

    /// Run `f` with realm `r` running.
    pub fn in_realm<T>(&mut self, r: u16, f: impl FnOnce(&mut Realm) -> T) -> T {
        let prev = self.current_realm;
        let mark = self.leave_for_now(r);
        self.switch_realm(r);
        let out = f(self);
        self.switch_realm(prev);
        self.left_realms.truncate(mark);
        out
    }

    /// Intrinsics of realm `r`.
    pub fn realm_intrinsics(&self, r: u16) -> &Intrinsics {
        if r == self.current_realm {
            return &self.intrinsics;
        }
        match self.realms.get(r as usize).and_then(Option::as_ref) {
            Some(rec) => &rec.intrinsics,
            None => &self.intrinsics,
        }
    }

    /// Global object of realm `r`.
    pub fn realm_global(&self, r: u16) -> ObjectId {
        if r == self.current_realm {
            return self.global;
        }
        match self.realms.get(r as usize).and_then(Option::as_ref) {
            Some(rec) => rec.global,
            None => self.global,
        }
    }

    /// GetFunctionRealm(f): the realm of a function object (bound functions
    /// and proxies: their target's); the running realm for other objects.
    /// A revoked proxy throws a TypeError.
    pub fn function_realm(&mut self, mut f: ObjectId) -> JsResult<u16> {
        for _ in 0..100_000 {
            match &self.obj(f).kind {
                ObjectKind::Function(c) => return Ok(c.code.realm.get()),
                ObjectKind::Native(n) => return Ok(n.realm),
                ObjectKind::Bound(b) => f = b.target,
                ObjectKind::Proxy { revoked: true, .. } => return self.type_error("Cannot perform operation on a revoked proxy"),
                ObjectKind::Proxy { target, .. } => f = *target,
                _ => return Ok(self.current_realm),
            }
        }
        Ok(self.current_realm)
    }

    /// The intrinsic of realm `r` that `id` is in the running realm (`id`
    /// itself when it is not an intrinsic or `r` is the running realm).
    pub fn same_intrinsic_in(&self, id: ObjectId, r: u16) -> ObjectId {
        if r == self.current_realm {
            return id;
        }
        let other = self.realm_intrinsics(r);
        let cur = &self.intrinsics;
        if let Some(i) = cur.fixed().iter().position(|&x| x == id) {
            return other.fixed()[i];
        }
        if let Some((k, _)) = cur.others.iter().find(|(_, &v)| v == id) {
            if let Some(&o) = other.others.get(k) {
                return o;
            }
        }
        id
    }

    /// GetPrototypeFromConstructor(new.target, default): `new.target.prototype`
    /// when it is an object, otherwise `default` (an intrinsic of the running
    /// realm) as found in new.target's realm. Abrupt completions propagate.
    pub fn proto_from_ctor(&mut self, nt: Value, default: ObjectId) -> JsResult<ObjectId> {
        let V::Object(nt) = nt.v() else { return Ok(default) };
        if let V::Object(p) = self.get(Value::Object(nt), crate::value::names::prototype())?.v() {
            return Ok(p);
        }
        // Resolving the fallback realm also validates proxies that the
        // prototype getter may have revoked.
        let r = self.function_realm(nt)?;
        Ok(self.same_intrinsic_in(default, r))
    }

    /// The realm of the code `depth` JavaScript frames below the innermost
    /// one (1: the caller of the running function), if there is such a
    /// frame. Natives push no frame: inside a native, 0 is its caller.
    pub fn frame_realm(&self, depth: usize) -> Option<u16> {
        let f = self.frames.iter().rev().nth(depth)?;
        // SAFETY: a frame's code is alive while the frame is (see `Frame::code`).
        Some(unsafe { f.code.as_ref() }.realm.get())
    }

    /// The realm whose code entered the innermost run loop (HTML's entry
    /// realm, approximately).
    pub fn entry_realm(&self) -> u16 {
        if self.realms.is_empty() { self.current_realm } else { self.entry_realm }
    }

    /// GC roots of the realms that are not running (weak realms aside, see
    /// [`Realm::set_realm_weak`]).
    pub(crate) fn trace_realms(&self, out: &mut Vec<ObjectId>) {
        for (r, rec) in self.realms.iter().enumerate() {
            let Some(rec) = rec else { continue };
            if self.weak_realms.get(r).is_some_and(Option::is_some) {
                continue;
            }
            rec.trace(out);
        }
        // A weak realm that is running is strong while it runs (see
        // `prepare_weak_realms`), with its host roots.
        if let Some(Some(extra)) = self.weak_realms.get(self.current_realm as usize) {
            out.extend(extra.iter().copied());
        }
    }

    /// Make realm `r` weak: from now on it lives only while one of its
    /// functions is reachable (with `roots`, host objects that live with
    /// it); once a collection finds none, it is dropped and
    /// [`Realm::on_realm_collected`] is called. For a frame's realm whose
    /// document is gone. The running realm stays alive while it runs.
    pub fn set_realm_weak(&mut self, r: u16, roots: Vec<ObjectId>) {
        if r == 0 && self.realms.is_empty() {
            return;
        }
        if r == 0 {
            // A function of that realm, which would keep it.
            self.await_native = None;
        }
        let r = r as usize;
        if self.weak_realms.len() <= r {
            self.weak_realms.resize_with(r + 1, || None);
        }
        self.weak_realms[r] = Some(roots);
    }

    /// Move a cached host object between its document realms' root sets.
    /// Live realms share `extra_roots`; a retired realm has its own weak set.
    pub fn move_host_root(&mut self, object: ObjectId, source: u16, destination: u16) {
        if source == destination {
            return;
        }
        let source_was_weak = if let Some(roots) = self.weak_realms.get_mut(source as usize).and_then(Option::as_mut) {
            roots.retain(|&root| root != object);
            true
        } else {
            false
        };
        let value = Value::Object(object);
        if let Some(roots) = self.weak_realms.get_mut(destination as usize).and_then(Option::as_mut) {
            self.extra_roots.retain(|root| root.as_object() != Some(object));
            roots.push(object);
        } else if source_was_weak {
            if !self.extra_roots.iter().any(|root| root.as_object() == Some(object)) {
                self.extra_roots.push(value.clone());
            }
        } else {
            return;
        }
        // An incremental mark may already have copied the previous root sets.
        self.heap.shade_value(&value);
    }

    /// Hand the weak realms and their roots to the collector, before a cycle
    /// starts; those of the running one and of the ones that native code comes
    /// back to go to `strong`.
    pub(crate) fn prepare_weak_realms(&mut self, strong: &mut Vec<ObjectId>) {
        if self.weak_realms.iter().all(Option::is_none) {
            return;
        }
        let mut list = Vec::new();
        for (r, extra) in self.weak_realms.iter().enumerate() {
            let Some(extra) = extra else { continue };
            if r == self.current_realm as usize {
                // Running: strong this cycle (its record is in the fields).
                continue;
            }
            let Some(rec) = self.realms.get(r).and_then(Option::as_ref) else { continue };
            let mut roots = extra.clone();
            rec.trace(&mut roots);
            roots.extend(self.template_cache.values().filter(|(_, tr, w)| *tr as usize == r && w.alive()).map(|(o, _, _)| *o));
            self.modules.trace_realm(r as u16, &mut roots);
            if self.left_realms.contains(&(r as u16)) {
                strong.extend(roots);
            } else {
                list.push((r as u16, roots));
            }
        }
        self.heap.set_weak_realms(list);
    }

    /// Drop the weak realms the last marking did not reach.
    pub(crate) fn reap_realms(&mut self) {
        let dead = self.heap.take_dead_realms();
        if !dead.is_empty() {
            // What is cached of their globals ends with them.
            crate::shape::bump_proto_epoch();
        }
        for r in dead {
            if r == self.current_realm {
                continue;
            }
            let i = r as usize;
            if let Some(slot) = self.realms.get_mut(i) {
                *slot = None;
            }
            if let Some(w) = self.weak_realms.get_mut(i) {
                *w = None;
            }
            self.template_cache.retain(|_, (_, tr, _)| *tr != r);
            {
                #[cfg(feature = "jit")]
                let _defer = crate::jit::DeferCode::begin();
                self.modules.release_realm(r);
            }
            self.free_realms.push(r);
            if let Some(hook) = self.on_realm_collected {
                hook(self, r);
            }
        }
    }

    /// Realms alive in this agent (made and not collected).
    pub fn live_realm_count(&self) -> usize {
        if self.realms.is_empty() {
            return 1;
        }
        1 + self.realms.iter().enumerate().filter(|(r, rec)| rec.is_some() && *r != self.current_realm as usize).count()
    }

    /// Is realm `r` collected (or never made)?
    pub fn realm_collected(&self, r: u16) -> bool {
        r != self.current_realm && !self.realms.is_empty() && self.realms.get(r as usize).is_none_or(Option::is_none)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejection_tracking_neither_pins_a_realm_nor_follows_a_recycled_slot() {
        let mut realm = Realm::new();
        let p = realm.new_promise_object();
        let _keep = realm.root(Value::Object(p));
        let frame = realm.create_realm();
        realm.in_realm(frame, |r| r.reject_promise(p, Value::str("reason")));
        assert_eq!(realm.take_unhandled_rejection_promises(), vec![p]);
        assert_eq!(realm.rejection_realm(p), Some(frame));
        realm.set_realm_weak(frame, Vec::new());
        realm.gc();
        realm.gc();
        assert!(realm.realm_collected(frame));
        assert_eq!(realm.rejection_realm(p), None);
        let next = realm.create_realm();
        assert_eq!(next, frame);
        realm.in_realm(next, |r| assert_eq!(r.rejection_realm(p), None));
    }

    #[test]
    fn weak_realm_modules_do_not_keep_it_alive() {
        let mut realm = Realm::new();
        let frame = realm.create_realm();
        realm.in_realm(frame, |r| {
            r.run_module("export function f() { return 1; } globalThis.g = () => f();", "https://example.test/frame.js").unwrap();
            r.run_jobs();
        });
        assert_eq!(realm.modules.len(), 1);
        realm.set_realm_weak(frame, Vec::new());
        realm.gc();
        realm.gc();
        assert!(realm.realm_collected(frame), "the frame's module records keep its realm alive");
        // The records are released with the realm: they hold no code.
        assert!(!realm.modules.holds_anything());
    }

    #[test]
    fn a_finished_await_does_not_keep_the_first_realm() {
        let mut realm = Realm::new();
        realm.eval("(async () => { await null; await null })(); var p = Promise.withResolvers(); (async () => { await p.promise; await null })();", "a.js").unwrap();
        realm.run_jobs();
        let frame = realm.create_realm();
        realm.set_realm_weak(0, Vec::new());
        // One that ends while the realm is weak already.
        realm.eval("p.resolve()", "a.js").unwrap();
        realm.run_jobs();
        realm.switch_realm(frame);
        realm.gc();
        realm.gc();
        assert!(realm.realm_collected(0), "the function of a finished await keeps its realm");
    }

    #[test]
    fn module_of_a_live_weak_realm_survives_collection() {
        let mut realm = Realm::new();
        let frame = realm.create_realm();
        let g = realm.in_realm(frame, |r| {
            r.run_module("let n = 41; export function f() { return ++n; } globalThis.g = f;", "https://example.test/frame.js").unwrap();
            r.run_jobs();
            let global = Value::Object(r.global);
            r.get(global, PropertyKey::from("g")).unwrap()
        });
        realm.extra_roots.push(g.clone());
        realm.set_realm_weak(frame, Vec::new());
        realm.gc();
        realm.gc();
        assert!(!realm.realm_collected(frame));
        let out = realm.call(g, Value::Undefined, &[]).unwrap();
        assert_eq!(out.as_number(), Some(42.0));
    }

    #[test]
    fn host_root_follows_its_document_realm() {
        let mut realm = Realm::new();
        let first = realm.create_realm();
        let second = realm.create_realm();
        realm.set_realm_weak(first, Vec::new());
        realm.set_realm_weak(second, Vec::new());
        let object = realm.new_object();
        realm.extra_roots.push(Value::Object(object));
        let is_strong = |realm: &Realm| realm.extra_roots.iter().any(|root| root.as_object() == Some(object));

        realm.move_host_root(object, 0, first);
        assert!(!is_strong(&realm));
        assert_eq!(realm.weak_realms[first as usize].as_deref(), Some(&[object][..]));

        realm.move_host_root(object, first, second);
        assert!(!is_strong(&realm));
        assert_eq!(realm.weak_realms[first as usize].as_deref(), Some(&[][..]));
        assert_eq!(realm.weak_realms[second as usize].as_deref(), Some(&[object][..]));

        realm.move_host_root(object, second, 0);
        assert!(is_strong(&realm));
        assert_eq!(realm.weak_realms[second as usize].as_deref(), Some(&[][..]));
    }

    /// Keep `f` by a property of the first realm's global: the marker comes to it late.
    fn keep(realm: &mut Realm, f: Value) {
        let g = realm.global;
        realm.define_property(g, PropertyKey::from("kept"), f, crate::heap::ALL);
    }

    /// A realm with one function that reaches no other function of it: a strict method, without
    /// prototype as its home object, that reads the realm's `k`, called once (the lookup is cached).
    fn lone_method(realm: &mut Realm) -> (u16, ObjectId) {
        let frame = realm.create_realm();
        let f = realm.in_realm(frame, |r| {
            let f = r.eval("'use strict'; var k = 41; Object.setPrototypeOf({ __proto__: null, m() { return k; } }.m, null)", "lone.js").unwrap();
            assert_eq!(r.call(f.clone(), Value::Undefined, &[]).unwrap().as_number(), Some(41.0));
            f
        });
        keep(realm, f.clone());
        realm.gc();
        realm.set_realm_weak(frame, Vec::new());
        (frame, f.as_object().unwrap())
    }

    fn change(realm: &mut Realm, f: ObjectId, n: u32) {
        let key = PropertyKey::from(format!("p{n}").as_str());
        realm.obj_mut(f).props.insert(key, crate::heap::Property::data(Value::from(n as f64), crate::heap::ALL));
    }

    #[test]
    fn a_function_changed_while_marking_keeps_its_weak_realm() {
        let mut realm = Realm::new();
        let (frame, f) = lone_method(&mut realm);
        assert!(!realm.gc_slice(crate::heap::GcBudget::units(1), false));
        assert!(realm.heap.marking);
        change(&mut realm, f, 1);
        while !realm.gc_slice(crate::heap::GcBudget::units(64), false) {}
        assert!(!realm.realm_collected(frame), "the realm of a reachable function is gone");
        assert_eq!(realm.call(Value::Object(f), Value::Undefined, &[]).unwrap().as_number(), Some(41.0));
        // Unchanged, and then unreachable, as before.
        realm.gc();
        assert!(!realm.realm_collected(frame));
        keep(&mut realm, Value::Undefined);
        realm.gc();
        realm.gc();
        assert!(realm.realm_collected(frame));
    }

    #[test]
    fn a_builtin_changed_while_marking_keeps_its_weak_realm() {
        let mut realm = Realm::new();
        let frame = realm.create_realm();
        let f = realm.in_realm(frame, |r| r.eval("Object.setPrototypeOf(Math.max, null)", "native.js").unwrap());
        keep(&mut realm, f.clone());
        realm.gc();
        realm.set_realm_weak(frame, Vec::new());
        assert!(!realm.gc_slice(crate::heap::GcBudget::units(1), false));
        change(&mut realm, f.as_object().unwrap(), 1);
        while !realm.gc_slice(crate::heap::GcBudget::units(64), false) {}
        assert!(!realm.realm_collected(frame), "the realm of a reachable built-in is gone");
    }

    #[test]
    fn a_weak_realm_that_runs_while_marking_is_kept() {
        let mut realm = Realm::new();
        let frame = realm.create_realm();
        realm.in_realm(frame, |r| r.eval("var k = 41; 0", "run.js").unwrap());
        realm.gc();
        realm.set_realm_weak(frame, Vec::new());
        assert!(!realm.gc_slice(crate::heap::GcBudget::units(1), false));
        // The host runs a script there: nothing that the marker saw refers to what it makes.
        let f = realm.in_realm(frame, |r| {
            while !r.gc_slice(crate::heap::GcBudget::units(64), false) {}
            assert!(r.heap.try_get(r.global).is_some(), "the running realm's global is gone");
            r.eval("'use strict'; (() => k)", "run.js").unwrap()
        });
        assert!(!realm.realm_collected(frame));
        assert_eq!(realm.call(f, Value::Undefined, &[]).unwrap().as_number(), Some(41.0));
    }

    #[test]
    fn a_weak_realm_whose_script_waits_for_a_call_is_kept() {
        let mut realm = Realm::new();
        let spin = realm.eval("(function () { for (var i = 0, a = []; i < 2000; i++) a.push({ i }); return a.length; })", "spin.js").unwrap();
        let _held = realm.root(spin.clone());
        let frame = realm.create_realm();
        realm.in_realm(frame, |r| {
            let g = r.global;
            r.define_property(g, PropertyKey::from("spin"), spin, crate::heap::ALL);
        });
        realm.set_realm_weak(frame, Vec::new());
        realm.gcx.stress = crate::realm::GC_STRESS_FULL;
        let r = realm.in_realm(frame, |r| r.eval("var k = 41; spin(); k + Object.keys({ a: 1 }).length", "wait.js").map_err(|e| r.error_to_string(&e)));
        assert!(!realm.realm_collected(frame), "the realm of a running script is gone");
        assert_eq!(r.unwrap().as_number(), Some(42.0));
    }

    /// Native code that runs another realm for a while has only the number of its own.
    #[test]
    fn a_weak_realm_that_native_code_comes_back_to_is_kept() {
        for stress in [crate::realm::GC_STRESS_FULL, crate::realm::GC_STRESS_INCREMENTAL] {
            let mut realm = Realm::new();
            let (frame, other) = (realm.create_realm(), realm.create_realm());
            realm.in_realm(frame, |r| r.eval("var k = 41", "frame.js").unwrap());
            realm.set_realm_weak(frame, Vec::new());
            realm.gcx.stress = stress;
            // (A function of it on the stack would keep it, too.)
            realm.gcx.scan = false;
            realm.in_realm(frame, |r| {
                r.in_realm(other, |r| {
                    for _ in 0..40 {
                        r.eval("for (var i = 0; i < 300; i++) ({ a: [i] })", "other.js").unwrap();
                    }
                });
                assert_eq!(r.current_realm, frame);
                assert_eq!(r.eval("k", "frame.js").unwrap().as_number(), Some(41.0));
            });
            assert!(!realm.realm_collected(frame) && realm.left_realms.is_empty());
            realm.gcx.stress = 0;
            realm.gc();
            realm.gc();
            assert!(realm.realm_collected(frame), "nothing comes back to it any more");
        }
    }
}
