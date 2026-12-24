//! "Muted errors" (HTML): a classic script of another origin, loaded without
//! CORS, may run, but the page may not learn what goes wrong inside it.
//!
//! Muting belongs to the script, not to the time it is loaded: it covers
//! every function the script defines, whenever it is called, and code that
//! those functions compile. What counts is the script that made an error, or
//! threw a value that is not one; an error of the page keeps its details even
//! if a muted script called the function that threw it.
//!
//! The embedder asks [`Realm::is_muted_error`] and
//! [`Realm::rejection_is_muted`] before it tells the page about an exception.

use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::builtins::function::BUILTIN_SCRIPT_PREFIX;
use crate::bytecode::FunctionCode;
use crate::heap::{MapData, Object, ObjectKind, PromiseState};
use crate::realm::Realm;
use crate::value::{ObjectId, Value, V};

#[derive(Default)]
pub(crate) struct Muted {
    /// The muted loads, by the address of their file name (see
    /// `FunctionCode::filename`), which the weak pointer keeps from reuse.
    loads: HashMap<usize, Weak<str>>,
    /// `loads` is pruned when it reaches this size.
    prune_at: usize,
    /// A WeakSet of the objects muted scripts made as errors or threw.
    pub(crate) errors: Option<ObjectId>,
    /// The primitive value a muted script threw last.
    primitive: Option<Value>,
}

fn address(file: &Rc<str>) -> usize {
    Rc::as_ptr(file) as *const u8 as usize
}

impl Realm {
    /// Run a classic script, muted or not. The error tells a compile error
    /// (`true`) from an exception.
    pub fn run_loaded_script(&mut self, source: &str, filename: &str, completion: bool, muted: bool) -> Result<Value, (bool, Value)> {
        if muted && self.muted.errors.is_none() {
            // Made here, where a collection has nothing to miss: errors are
            // noted while objects are held by native code alone.
            self.muted.errors = Some(self.alloc(Object::new(None, ObjectKind::WeakSet(Box::new(MapData::default())))));
        }
        let code = match self.compile_script_cached(source, filename, completion) {
            Ok(code) => code,
            Err(e) => {
                if muted {
                    self.mute_value(&e);
                }
                return Err((true, e));
            }
        };
        if muted {
            self.mute_code(&code);
        }
        self.run_script(code).map_err(|e| (false, e))
    }

    fn mute_code(&mut self, code: &FunctionCode) {
        let loads = &mut self.muted.loads;
        if loads.len() >= self.muted.prune_at {
            loads.retain(|_, file| file.strong_count() > 0);
            self.muted.prune_at = (loads.len() * 2).max(64);
        }
        loads.insert(address(&code.filename), Rc::downgrade(&code.filename));
    }

    /// Code compiled from a string by the running script (`eval`,
    /// `Function`, a timer's string) is as muted as that script.
    pub(crate) fn inherit_muting(&mut self, code: &FunctionCode) {
        if self.running_script_is_muted() == Some(true) {
            self.mute_code(code);
        }
    }

    /// [`Realm::eval`] of a string that the running script supplied.
    pub fn eval_for_running_script(&mut self, source: &str, filename: &str) -> Result<Value, Value> {
        let code = self.compile_script_cached(source, filename, true)?;
        self.inherit_muting(&code);
        self.run_script(code)
    }

    /// Is the innermost running script muted? `None`: no script is running.
    /// The embedder's own scripts do not count.
    fn running_script_is_muted(&self) -> Option<bool> {
        if self.muted.loads.is_empty() {
            return Some(false);
        }
        let frame = self.frames.iter().rev().find(|f| !f.code().filename.starts_with(BUILTIN_SCRIPT_PREFIX))?;
        Some(self.muted.loads.contains_key(&address(&frame.code().filename)))
    }

    /// `error` was just made: remember it if a muted script is running.
    #[inline]
    pub(crate) fn note_new_error(&mut self, error: ObjectId) {
        if !self.muted.loads.is_empty() && self.running_script_is_muted() == Some(true) {
            self.mute_value(&Value::Object(error));
        }
    }

    /// `value` is thrown, or a promise rejected with it, in the running script.
    #[inline]
    pub(crate) fn note_thrown(&mut self, value: &Value) {
        if !self.muted.loads.is_empty() {
            self.note_thrown_slow(value);
        }
    }

    #[cold]
    fn note_thrown_slow(&mut self, value: &Value) {
        // An error belongs to the script that made it.
        if value.as_object().is_some_and(|o| matches!(self.obj(o).kind, ObjectKind::Error)) || self.is_muted_error(value) {
            return;
        }
        match self.running_script_is_muted() {
            Some(true) => self.mute_value(value),
            Some(false) if !value.is_object() => self.muted.primitive = None,
            _ => {}
        }
    }

    fn mute_value(&mut self, value: &Value) {
        let V::Object(_) = value.v() else {
            self.muted.primitive = Some(value.clone());
            return;
        };
        let Some(set) = self.muted.errors else { return };
        if let ObjectKind::WeakSet(data) = &mut self.obj_mut(set).kind {
            if !data.has(value) {
                data.set(value.clone(), value.clone());
            }
        }
    }

    /// Was `value`, an exception, made or thrown by a muted script?
    pub fn is_muted_error(&self, value: &Value) -> bool {
        if value.is_object() {
            return self.muted.errors.is_some_and(|set| matches!(&self.obj(set).kind, ObjectKind::WeakSet(data) if data.has(value)));
        }
        self.muted.primitive.as_ref().is_some_and(|muted| self.same_value(muted, value))
    }

    /// Is a promise made now a muted script's own?
    #[inline]
    pub(crate) fn makes_muted_promise(&self) -> bool {
        !self.muted.loads.is_empty() && self.running_script_is_muted() == Some(true)
    }

    /// Is the rejection of a promise with `reason` muted? `own`: a muted
    /// script made the promise. That decides for a primitive that native code
    /// passes on with no script running (a timer that calls the rejecting
    /// function itself, `finally()`).
    pub(crate) fn rejects_muted(&mut self, own: bool, reason: &Value) -> bool {
        self.note_thrown(reason);
        self.is_muted_error(reason) || (own && !reason.is_object() && self.running_script_is_muted().is_none())
    }

    /// Does the reason of the rejected promise `p` come from a muted script?
    pub fn rejection_is_muted(&self, p: ObjectId) -> bool {
        match &self.obj(p).kind {
            ObjectKind::Promise(pd) => pd.state == PromiseState::Rejected && (pd.muted || (pd.value.is_object() && self.is_muted_error(&pd.value))),
            _ => false,
        }
    }

    /// A task or job starts. `reason`: that of a muted rejection it passes
    /// on. What an earlier one threw is over.
    #[inline]
    pub(crate) fn begin_job_muting(&mut self, reason: Option<&Value>) {
        self.muted.primitive = reason.filter(|v| !v.is_object()).cloned();
    }
}
