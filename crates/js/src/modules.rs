//! ECMAScript modules (ECMA-262 §16.2): module records, host loading,
//! linking, evaluation (including top-level `await`), namespace objects,
//! `import.meta` and dynamic `import()`.
//!
//! # Design
//!
//! A source module is compiled (see [`crate::compiler::compile_module`])
//! into an *environment function* whose scope is the module environment.
//! Running it once at link time initialises TDZ slots, hoists top-level
//! function declarations and returns the module *body* as an async arrow
//! closing over that scope. Import bindings are slots of the module scope
//! that hold a [`ObjectKind::ModuleBinding`] reference to the exporter's
//! slot (or a namespace object); the `GetImport` instruction dereferences
//! it on every read, so imports are live bindings with TDZ checks.
//!
//! Evaluation runs dependencies depth-first, post-order, once each. Every
//! body is async: a body without `await` settles synchronously, so the
//! evaluator checks the returned promise and only defers dependents when a
//! dependency is still pending (top-level `await`). Cycles are tolerated:
//! a module already on the evaluation stack is skipped.
//!
//! The host supplies a loader ([`Realm::set_module_loader`]) that resolves
//! a specifier against the referrer URL, fetches, compiles and caches.

use crate::builtins::promise::perform_then_native;
use crate::value::V;
use crate::bytecode::FunctionCode;
use crate::compiler::{CompiledModule, DEFAULT_EXPORT_BINDING};
use crate::heap::*;
use crate::ast::ImportPhase;
use crate::interop::JsResult;
use crate::realm::{Realm, SYM_TO_STRING_TAG};
use crate::value::*;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Index of a module record in the realm's registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleId(pub u32);

/// `[[Status]]` of a module record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleStatus {
    Unlinked,
    Linking,
    Linked,
    /// On the evaluation stack (synchronous part of `Evaluate()`).
    Evaluating,
    /// Waiting for an async dependency or for its own top-level `await`.
    EvaluatingAsync,
    Evaluated,
    /// Evaluation threw; the error is kept and rethrown to later importers.
    Errored,
}

/// What an import (or indirect export) asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportName {
    /// A named export (`"default"` for default imports).
    Name(String),
    /// The whole namespace (`import * as ns`, `export * as ns from`).
    Namespace(ImportPhase),
}

/// `import { import_name as local_name } from "module_request"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportEntry {
    pub module_request: String,
    pub import_name: ImportName,
    pub local_name: String,
}

/// `export { local_name as export_name }` of a binding of this module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalExport {
    pub export_name: String,
    pub local_name: String,
}

/// `export { import_name as export_name } from "module_request"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndirectExport {
    pub export_name: String,
    pub module_request: String,
    pub import_name: ImportName,
}

/// Host hook resolving + fetching + compiling a module:
/// `(realm, referrer_url, specifier) -> module id`. It must return the
/// cached id for URLs it has already loaded.
/// Prefix of a module request carrying a `type` import attribute (see
/// [`module_request`]).
const MODULE_TYPE_PREFIX: &str = "\u{0}type=";

/// The module request string for `specifier` with the import attribute
/// `type` (HTML: the module type). Module records keep requests as
/// strings; a request with a type is `"\0type=<type>\0<specifier>"`, so
/// the same specifier imported with different types are different
/// requests, as with ModuleRequest records.
pub fn module_request(specifier: &str, ty: Option<&str>) -> String {
    match ty {
        Some(ty) => format!("{MODULE_TYPE_PREFIX}{ty}\u{0}{specifier}"),
        None => specifier.to_string(),
    }
}

/// Split a module request made by [`module_request`] into its specifier
/// and `type` attribute.
pub fn split_module_request(request: &str) -> (&str, Option<&str>) {
    if let Some(rest) = request.strip_prefix(MODULE_TYPE_PREFIX) {
        if let Some((ty, spec)) = rest.split_once('\u{0}') {
            return (spec, Some(ty));
        }
    }
    (request, None)
}

pub type ModuleLoader = Box<dyn FnMut(&mut Realm, &str, &str) -> Result<ModuleId, Value>>;

/// Host hook called once per module when its `import.meta` object is
/// created (after `url` is set), e.g. to add `resolve`.
pub type ImportMetaHook = Box<dyn FnMut(&mut Realm, ModuleId, ObjectId)>;
/// Asked before an `import()` loads its module graph, with the importing
/// script's URL, the module request and the job that does it. `true`: the host
/// calls the job again (it is asked again then) once it has what is missing,
/// so that loading does not wait for the network on this thread.
pub type ImportWaiter = fn(&mut Realm, &str, &str, Value) -> bool;

/// A Source Text Module Record (or a synthetic one for JSON/CSS modules).
pub struct ModuleRecord {
    pub url: String,
    pub status: ModuleStatus,
    /// `[[RequestedModules]]` in source order, without duplicates.
    pub requested: Vec<String>,
    /// Ordered requests distinguished by phase, indexing `requested`.
    requests_by_phase: Vec<(usize, ImportPhase)>,
    pub imports: Vec<ImportEntry>,
    pub local_exports: Vec<LocalExport>,
    pub indirect_exports: Vec<IndirectExport>,
    /// `export * from "m"` requests.
    pub star_exports: Vec<String>,
    /// Specifier → loaded module (filled while linking).
    resolved: HashMap<String, ModuleId>,
    /// Environment function (`None` for synthetic modules).
    code: Option<Rc<FunctionCode>>,
    /// Module-scope slot of each top-level binding.
    slots: HashMap<String, u16>,
    /// The module environment (a scope object).
    env: Option<ObjectId>,
    /// Body closure (async arrow), created with the environment.
    body: Option<ObjectId>,
    namespace: Option<ObjectId>,
    deferred_namespace: Option<ObjectId>,
    meta: Option<ObjectId>,
    error: Option<Value>,
    /// `[[TopLevelCapability]]`: the promise `Evaluate()` returns when this
    /// module is the evaluation entry point (or the root of its cycle).
    completion: Option<ObjectId>,
    /// `[[PendingAsyncDependencies]]`.
    pending_deps: usize,
    /// `[[HasTLA]]`.
    has_tla: bool,
    /// `[[DFSIndex]]` / `[[DFSAncestorIndex]]`.
    dfs_index: u32,
    dfs_ancestor: u32,
    /// `[[CycleRoot]]`.
    cycle_root: Option<ModuleId>,
    /// `[[AsyncEvaluation]]` while the asynchronous evaluation is pending
    /// (cleared when it completes, the spec's DONE order).
    async_evaluation: bool,
    /// `[[AsyncEvaluationOrder]]`.
    async_order: u64,
    /// `[[AsyncParentModules]]`.
    async_parents: Vec<ModuleId>,
    /// The realm that compiled the module: its objects live with that
    /// realm (see [`ModuleRegistry::trace`]).
    realm: u16,
}

impl ModuleRecord {
    fn new(url: &str) -> ModuleRecord {
        ModuleRecord {
            url: url.to_string(),
            status: ModuleStatus::Unlinked,
            requested: Vec::new(),
            requests_by_phase: Vec::new(),
            imports: Vec::new(),
            local_exports: Vec::new(),
            indirect_exports: Vec::new(),
            star_exports: Vec::new(),
            resolved: HashMap::new(),
            code: None,
            slots: HashMap::new(),
            env: None,
            body: None,
            namespace: None,
            deferred_namespace: None,
            meta: None,
            error: None,
            completion: None,
            pending_deps: 0,
            has_tla: false,
            dfs_index: 0,
            dfs_ancestor: 0,
            cycle_root: None,
            async_evaluation: false,
            async_order: 0,
            async_parents: Vec::new(),
            realm: 0,
        }
    }

    fn request(&mut self, specifier: &str, phase: ImportPhase) {
        let index = self.requested.iter().position(|name| name == specifier).unwrap_or_else(|| {
            let index = self.requested.len();
            self.requested.push(specifier.to_string());
            index
        });
        if !self.requests_by_phase.contains(&(index, phase)) {
            self.requests_by_phase.push((index, phase));
        }
    }

    /// Fill requests and import/export entries from the module's AST
    /// (ParseModule steps 4–10, including turning re-exported imports into
    /// indirect exports).
    fn collect_entries(&mut self, program: &crate::ast::Program) {
        use crate::ast::{ExportDecl, StmtKind};
        for s in &program.body {
            match &s.kind {
                StmtKind::Import(d) => {
                    self.request(&d.source, d.phase);
                    if let Some(l) = &d.default {
                        self.imports.push(ImportEntry { module_request: d.source.clone(), import_name: ImportName::Name("default".into()), local_name: l.clone() });
                    }
                    if let Some(l) = &d.namespace {
                        self.imports.push(ImportEntry { module_request: d.source.clone(), import_name: ImportName::Namespace(d.phase), local_name: l.clone() });
                    }
                    for (imported, local) in &d.named {
                        self.imports.push(ImportEntry { module_request: d.source.clone(), import_name: ImportName::Name(imported.clone()), local_name: local.clone() });
                    }
                }
                StmtKind::Export(e) => match e {
                    ExportDecl::DefaultExpr(_) => self.local_exports.push(LocalExport { export_name: "default".into(), local_name: DEFAULT_EXPORT_BINDING.into() }),
                    ExportDecl::DefaultDecl(d) => {
                        let name = match &d.kind {
                            StmtKind::FunctionDecl(f) => f.name.as_ref().map(|n| n.to_string()),
                            StmtKind::ClassDecl(c) => c.name.as_ref().map(|n| n.to_string()),
                            _ => None,
                        };
                        let local_name = name.unwrap_or_else(|| DEFAULT_EXPORT_BINDING.into());
                        self.local_exports.push(LocalExport { export_name: "default".into(), local_name });
                    }
                    ExportDecl::Decl(d) => {
                        let mut names = Vec::new();
                        match &d.kind {
                            StmtKind::VarDecl(v) => {
                                for decl in &v.declarations {
                                    crate::compiler::Compiler::collect_pattern_names(&decl.target, &mut names);
                                }
                            }
                            StmtKind::FunctionDecl(f) => names.extend(f.name.as_ref().map(|n| n.to_string())),
                            StmtKind::ClassDecl(c) => names.extend(c.name.as_ref().map(|n| n.to_string())),
                            _ => {}
                        }
                        for n in names {
                            self.local_exports.push(LocalExport { export_name: n.clone(), local_name: n });
                        }
                    }
                    ExportDecl::Named { specifiers, source: Some(src) } => {
                        self.request(src, ImportPhase::Evaluation);
                        for (local, exported) in specifiers {
                            self.indirect_exports.push(IndirectExport { export_name: exported.clone(), module_request: src.clone(), import_name: ImportName::Name(local.clone()) });
                        }
                    }
                    ExportDecl::Named { specifiers, source: None } => {
                        for (local, exported) in specifiers {
                            self.local_exports.push(LocalExport { export_name: exported.clone(), local_name: local.clone() });
                        }
                    }
                    ExportDecl::All { source, namespace } => {
                        self.request(source, ImportPhase::Evaluation);
                        match namespace {
                            Some(ns) => self.indirect_exports.push(IndirectExport { export_name: ns.clone(), module_request: source.clone(), import_name: ImportName::Namespace(ImportPhase::Evaluation) }),
                            None => self.star_exports.push(source.clone()),
                        }
                    }
                },
                _ => {}
            }
        }
        // `import { a } from "m"; export { a }` re-exports m's binding
        // directly (namespace imports stay local: the slot holds the object).
        let imports = &self.imports;
        let mut indirect = Vec::new();
        self.local_exports.retain(|le| match imports.iter().find(|ie| ie.local_name == le.local_name) {
            Some(ie) if matches!(ie.import_name, ImportName::Name(_)) => {
                indirect.push(IndirectExport { export_name: le.export_name.clone(), module_request: ie.module_request.clone(), import_name: ie.import_name.clone() });
                false
            }
            _ => true,
        });
        self.indirect_exports.extend(indirect);
    }
}

/// [`ModuleRecord::realm`] of a record released with its realm.
const RELEASED: u16 = u16::MAX;

/// All modules of a realm plus the host hooks.
#[derive(Default)]
pub struct ModuleRegistry {
    records: Vec<ModuleRecord>,
    loader: Option<ModuleLoader>,
    meta_hook: Option<ImportMetaHook>,
    import_waiter: Option<ImportWaiter>,
    /// Nesting depth of loads performed on behalf of `import()`.
    dynamic_loads: u32,
    /// Source of `[[AsyncEvaluationOrder]]` values.
    async_counter: u64,
}

impl ModuleRegistry {
    /// Number of module records.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// GC roots held by the module records of the realms `strong` accepts.
    /// The records of a weak realm (several browsing contexts sharing one
    /// agent: a frame whose document is gone) live with it instead, see
    /// [`ModuleRegistry::trace_realm`]: as strong roots they would keep
    /// the realm, its heap and its native code alive for good.
    pub(crate) fn trace(&self, out: &mut Vec<Value>, strong: impl Fn(u16) -> bool) {
        for r in self.records.iter().filter(|r| strong(r.realm)) {
            r.trace(out);
        }
    }

    /// Objects of the module records of realm `realm`.
    pub(crate) fn trace_realm(&self, realm: u16, out: &mut Vec<ObjectId>) {
        let mut values = Vec::new();
        for r in self.records.iter().filter(|r| r.realm == realm) {
            r.trace(&mut values);
        }
        out.extend(values.iter().filter_map(Value::as_object));
    }

    /// Does a record still hold code or objects?
    #[cfg(test)]
    pub(crate) fn holds_anything(&self) -> bool {
        self.records.iter().any(|r| {
            let mut out = Vec::new();
            r.trace(&mut out);
            r.code.is_some() || !out.is_empty()
        })
    }

    /// Drop what the module records of collected realm `realm` hold (their
    /// code and objects): nothing can run or import them any more. The
    /// records stay (module ids are indices) but match no URL.
    pub(crate) fn release_realm(&mut self, realm: u16) {
        for r in self.records.iter_mut().filter(|r| r.realm == realm) {
            *r = ModuleRecord::new("");
            r.status = ModuleStatus::Evaluated;
            r.realm = RELEASED;
        }
    }
}

impl ModuleRecord {
    fn trace(&self, out: &mut Vec<Value>) {
        for id in [self.env, self.body, self.namespace, self.deferred_namespace, self.meta, self.completion].into_iter().flatten() {
            out.push(Value::Object(id));
        }
        if let Some(e) = &self.error {
            out.push(e.clone());
        }
    }
}

/// Result of ResolveExport.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Resolution {
    /// A binding (by local name) in a module's environment.
    Binding(ModuleId, String),
    /// The namespace object of a module.
    Namespace(ModuleId, ImportPhase),
}

enum Resolved {
    Found(Resolution),
    NotFound,
    Ambiguous,
}

/// First capture of the running native function.
fn capture(realm: &Realm, i: usize) -> Value {
    realm.current_native().map(|f| realm.native_captures(f)).and_then(|c| c.get(i).cloned()).unwrap_or(Value::Undefined)
}

fn captured_module(realm: &Realm) -> ModuleId {
    ModuleId(capture(realm, 0).as_number().unwrap_or(0.0) as u32)
}

fn first_arg(args: &[Value]) -> Value {
    args.first().cloned().unwrap_or(Value::Undefined)
}

impl Realm {
    fn rec(&self, id: ModuleId) -> &ModuleRecord {
        &self.modules.records[id.0 as usize]
    }

    fn rec_mut(&mut self, id: ModuleId) -> &mut ModuleRecord {
        &mut self.modules.records[id.0 as usize]
    }

    // ----------------------------------------------------------- creation

    /// Parse and compile a module. The record starts `Unlinked`.
    pub fn compile_module(&mut self, source: &str, url: &str) -> JsResult<ModuleId> {
        let source: &str = &crate::value::escape_source(source);
        let validation = crate::validate::start(source);
        let program = match crate::parser::parse_program_validating(source, true, validation.as_ref()) {
            Ok(p) => p,
            Err(e) => {
                let msg = format!("{} ({}:{}:{})", e.message, url, e.line, e.column);
                return Err(self.new_error("SyntaxError", &msg));
            }
        };
        if let Some(e) = validation.and_then(|v| v.finish()) {
            let msg = format!("{} ({}:{}:{})", e.message, url, e.line, e.column);
            return Err(self.new_error("SyntaxError", &msg));
        }
        let id = ModuleId(self.modules.records.len() as u32);
        let CompiledModule { code, slots } = match crate::compiler::compile_module(&program, url, source, id.0) {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("{} ({}:{}:{})", e.message, url, e.pos.line, e.pos.column);
                return Err(self.new_error("SyntaxError", &msg));
            }
        };
        self.adopt_code(&code);
        let mut rec = ModuleRecord::new(url);
        rec.code = Some(code);
        rec.slots = slots;
        rec.has_tla = program.has_top_level_await;
        rec.collect_entries(&program);
        rec.realm = self.current_realm;
        self.modules.records.push(rec);
        Ok(id)
    }

    /// Create a synthetic module whose exports are fixed values (JSON
    /// modules export `default`; CSS module stubs likewise).
    pub fn create_synthetic_module(&mut self, url: &str, exports: Vec<(String, Value)>) -> ModuleId {
        let mut rec = ModuleRecord::new(url);
        let mut values = Vec::with_capacity(exports.len());
        for (i, (name, value)) in exports.into_iter().enumerate() {
            rec.slots.insert(name.clone(), i as u16);
            rec.local_exports.push(LocalExport { export_name: name.clone(), local_name: name });
            values.push(value);
        }
        let env = self.alloc(Object::new(None, ObjectKind::Scope(ScopeBox::from_values(values, None, None))));
        rec.env = Some(env);
        rec.realm = self.current_realm;
        let id = ModuleId(self.modules.records.len() as u32);
        self.modules.records.push(rec);
        id
    }

    /// Install the host module loader used for static and dynamic imports.
    pub fn set_module_loader(&mut self, loader: ModuleLoader) {
        self.modules.loader = Some(loader);
    }

    /// Install the hook that may put an `import()` off (see [`ImportWaiter`]).
    pub fn set_import_waiter(&mut self, waiter: ImportWaiter) {
        self.modules.import_waiter = Some(waiter);
    }

    /// Install a hook that decorates `import.meta` objects.
    pub fn set_import_meta_hook(&mut self, hook: ImportMetaHook) {
        self.modules.meta_hook = Some(hook);
    }

    /// Whether the loader is currently running for a dynamic `import()`
    /// (lets hosts word fetch errors like browsers do).
    pub fn is_dynamic_module_load(&self) -> bool {
        self.modules.dynamic_loads > 0
    }

    pub fn module_url(&self, id: ModuleId) -> &str {
        &self.rec(id).url
    }

    pub fn module_status(&self, id: ModuleId) -> ModuleStatus {
        self.rec(id).status
    }

    /// The evaluation error of an `Errored` module.
    pub fn module_error(&self, id: ModuleId) -> Option<Value> {
        self.rec(id).error.clone()
    }

    /// The module's requested specifiers, in source order.
    pub fn module_requests(&self, id: ModuleId) -> &[String] {
        &self.rec(id).requested
    }

    /// Call the host loader for `specifier` imported from `referrer`.
    pub fn load_imported_module(&mut self, referrer: &str, specifier: &str) -> JsResult<ModuleId> {
        let Some(mut loader) = self.modules.loader.take() else {
            return Err(self.new_error("TypeError", &format!("Cannot import module '{specifier}': no module loader is installed")));
        };
        let r = loader(self, referrer, specifier);
        if self.modules.loader.is_none() {
            self.modules.loader = Some(loader);
        }
        let id = r?;
        if id.0 as usize >= self.modules.records.len() {
            return Err(self.new_error("TypeError", &format!("Module loader returned an invalid module for '{specifier}'")));
        }
        Ok(id)
    }

    // ------------------------------------------------------------ linking

    /// Link a module graph: load every dependency through the loader,
    /// create module environments (hoisting functions), resolve exports
    /// and bind imports.
    pub fn link_module(&mut self, id: ModuleId) -> JsResult<()> {
        let mut order = Vec::new();
        let mut visited = HashSet::new();
        self.load_graph(id, &mut visited, &mut order)?;
        let fresh: Vec<ModuleId> = order.into_iter().filter(|m| self.rec(*m).status == ModuleStatus::Unlinked).collect();
        for &m in &fresh {
            self.rec_mut(m).status = ModuleStatus::Linking;
        }
        let result = self.link_fresh(&fresh);
        let status = if result.is_ok() { ModuleStatus::Linked } else { ModuleStatus::Unlinked };
        for &m in &fresh {
            self.rec_mut(m).status = status;
        }
        result
    }

    fn link_fresh(&mut self, fresh: &[ModuleId]) -> JsResult<()> {
        for &m in fresh {
            self.init_environment(m)?;
        }
        for &m in fresh {
            self.bind_imports(m)?;
        }
        Ok(())
    }

    /// Depth-first load of every module reachable from `id`; `order` gets
    /// the post-order.
    fn load_graph(&mut self, id: ModuleId, visited: &mut HashSet<ModuleId>, order: &mut Vec<ModuleId>) -> JsResult<()> {
        if !visited.insert(id) || self.rec(id).status != ModuleStatus::Unlinked {
            return Ok(());
        }
        let url = self.rec(id).url.clone();
        for spec in self.rec(id).requested.clone() {
            let dep = match self.rec(id).resolved.get(&spec) {
                Some(d) => *d,
                None => {
                    let d = self.load_imported_module(&url, &spec)?;
                    self.rec_mut(id).resolved.insert(spec, d);
                    d
                }
            };
            self.load_graph(dep, visited, order)?;
        }
        order.push(id);
        Ok(())
    }

    /// InitializeEnvironment (environment part): run the environment
    /// function once to get the module scope and the body closure.
    fn init_environment(&mut self, id: ModuleId) -> JsResult<()> {
        if self.rec(id).env.is_some() {
            return Ok(());
        }
        let Some(code) = self.rec(id).code.clone() else { return Ok(()) };
        let body = self.run_script(code)?;
        let V::Object(body) = body.v() else {
            return Err(self.new_error("TypeError", "module environment did not produce a body"));
        };
        let env = match &self.obj(body).kind {
            ObjectKind::Function(c) => c.scope,
            _ => None,
        };
        let rec = self.rec_mut(id);
        rec.body = Some(body);
        rec.env = env;
        Ok(())
    }

    fn missing_export_error(&mut self, specifier: &str, name: &str, ambiguous: bool) -> Value {
        let msg = if ambiguous {
            format!("The requested module '{specifier}' contains conflicting star exports for name '{name}'")
        } else {
            format!("The requested module '{specifier}' does not provide an export named '{name}'")
        };
        self.new_error("SyntaxError", &msg)
    }

    /// Write every import binding of `id` and validate indirect exports.
    fn bind_imports(&mut self, id: ModuleId) -> JsResult<()> {
        for ie in self.rec(id).imports.clone() {
            let Some(&dep) = self.rec(id).resolved.get(&ie.module_request) else { continue };
            let value = match &ie.import_name {
                ImportName::Namespace(phase) => Value::Object(self.namespace_object(dep, *phase)?),
                ImportName::Name(n) => match self.resolve_export(dep, n, &mut Vec::new()) {
                    Resolved::Found(r) => self.resolution_value(r)?,
                    Resolved::NotFound => return Err(self.missing_export_error(&ie.module_request, n, false)),
                    Resolved::Ambiguous => return Err(self.missing_export_error(&ie.module_request, n, true)),
                },
            };
            let (env, slot) = (self.rec(id).env, self.rec(id).slots.get(&ie.local_name).copied());
            if let (Some(env), Some(slot)) = (env, slot) {
                if let ObjectKind::Scope(s) = &mut self.obj_mut(env).kind {
                    s.slots[slot as usize] = value;
                }
            }
        }
        for ie in self.rec(id).indirect_exports.clone() {
            match self.resolve_export(id, &ie.export_name, &mut Vec::new()) {
                Resolved::Found(_) => {}
                Resolved::NotFound | Resolved::Ambiguous => {
                    let name = match &ie.import_name {
                        ImportName::Name(n) => n.clone(),
                        ImportName::Namespace(_) => "*".to_string(),
                    };
                    let ambiguous = matches!(self.resolve_export(id, &ie.export_name, &mut Vec::new()), Resolved::Ambiguous);
                    return Err(self.missing_export_error(&ie.module_request, &name, ambiguous));
                }
            }
        }
        Ok(())
    }

    /// ResolveExport (§16.2.1.6.3) with a resolve set for cycles.
    fn resolve_export(&self, id: ModuleId, name: &str, set: &mut Vec<(ModuleId, String)>) -> Resolved {
        if set.iter().any(|(m, n)| *m == id && n == name) {
            return Resolved::NotFound; // circular import request
        }
        set.push((id, name.to_string()));
        let rec = self.rec(id);
        if let Some(le) = rec.local_exports.iter().find(|e| e.export_name == name) {
            // Re-exporting an imported namespace object resolves to that
            // namespace, so two modules re-exporting the same one agree.
            if let Some(import) = rec.imports.iter().find(|i| i.local_name == le.local_name) {
                if let ImportName::Namespace(phase) = import.import_name {
                    if let Some(&dep) = rec.resolved.get(&import.module_request) {
                        return Resolved::Found(Resolution::Namespace(dep, phase));
                    }
                }
            }
            return Resolved::Found(Resolution::Binding(id, le.local_name.clone()));
        }
        if let Some(ie) = rec.indirect_exports.iter().find(|e| e.export_name == name) {
            let Some(&dep) = rec.resolved.get(&ie.module_request) else { return Resolved::NotFound };
            return match &ie.import_name {
                ImportName::Namespace(phase) => Resolved::Found(Resolution::Namespace(dep, *phase)),
                ImportName::Name(n) => self.resolve_export(dep, n, set),
            };
        }
        if name == "default" {
            return Resolved::NotFound;
        }
        let mut star: Option<Resolution> = None;
        for req in &rec.star_exports {
            let Some(&dep) = rec.resolved.get(req) else { continue };
            match self.resolve_export(dep, name, set) {
                Resolved::Ambiguous => return Resolved::Ambiguous,
                Resolved::NotFound => {}
                Resolved::Found(r) => match &star {
                    None => star = Some(r),
                    Some(s) if *s != r => return Resolved::Ambiguous,
                    Some(_) => {}
                },
            }
        }
        star.map(Resolved::Found).unwrap_or(Resolved::NotFound)
    }

    /// GetExportedNames (§16.2.1.6.2).
    fn exported_names(&self, id: ModuleId, visited: &mut Vec<ModuleId>) -> Vec<String> {
        if visited.contains(&id) {
            return Vec::new();
        }
        visited.push(id);
        let rec = self.rec(id);
        let mut names: Vec<String> = rec.local_exports.iter().map(|e| e.export_name.clone()).chain(rec.indirect_exports.iter().map(|e| e.export_name.clone())).collect();
        for req in &rec.star_exports {
            let Some(&dep) = rec.resolved.get(req) else { continue };
            for n in self.exported_names(dep, visited) {
                if n != "default" && !names.contains(&n) {
                    names.push(n);
                }
            }
        }
        names
    }

    /// The value stored in an import slot for a resolution: a binding
    /// reference (live) or a namespace object.
    fn resolution_value(&mut self, r: Resolution) -> JsResult<Value> {
        match r {
            Resolution::Namespace(m, phase) => Ok(Value::Object(self.namespace_object(m, phase)?)),
            Resolution::Binding(m, local) => {
                if self.rec(m).env.is_none() {
                    self.init_environment(m)?;
                }
                let (env, slot) = (self.rec(m).env, self.rec(m).slots.get(&local).copied());
                let (Some(scope), Some(slot)) = (env, slot) else {
                    let url = self.rec(m).url.clone();
                    return Err(self.new_error("ReferenceError", &format!("Module '{url}' has no binding '{local}'")));
                };
                let name = if local == DEFAULT_EXPORT_BINDING { JsStr::new("default") } else { JsStr::new(&local) };
                Ok(Value::Object(self.alloc(Object::new(None, ObjectKind::ModuleBinding { scope, slot: slot as u32, name }))))
            }
        }
    }

    /// Read an import slot: dereference a module binding reference (TDZ
    /// checked); other values (namespace objects) are returned as is.
    pub(crate) fn read_import_slot(&mut self, v: Value) -> JsResult<Value> {
        let V::Object(id) = v.v() else { return Ok(v) };
        let (scope, slot, name) = match &self.obj(id).kind {
            ObjectKind::ModuleBinding { scope, slot, name } => (*scope, *slot, name.clone()),
            _ => return Ok(v),
        };
        let target = match &self.obj(scope).kind {
            ObjectKind::Scope(s) => s.slots.get(slot as usize).cloned().unwrap_or(Value::Undefined),
            _ => Value::Undefined,
        };
        if target.is_empty() {
            return Err(self.new_error("ReferenceError", &format!("Cannot access '{}' before initialization", name)));
        }
        Ok(target)
    }

    // ---------------------------------------------------------- namespace

    /// GetModuleNamespace: the module namespace exotic object (an
    /// approximation: a non-extensible null-prototype object whose
    /// properties are enumerable getters over live bindings, sorted by
    /// name, with `Symbol.toStringTag` = "Module").
    pub fn module_namespace(&mut self, id: ModuleId) -> JsResult<Value> {
        Ok(Value::Object(self.namespace_object(id, ImportPhase::Evaluation)?))
    }

    fn namespace_object(&mut self, id: ModuleId, phase: ImportPhase) -> JsResult<ObjectId> {
        let cached = match phase {
            ImportPhase::Evaluation => self.rec(id).namespace,
            ImportPhase::Defer => self.rec(id).deferred_namespace,
        };
        if let Some(ns) = cached {
            return Ok(ns);
        }
        let ns = self.new_object_with_proto(None);
        match phase {
            ImportPhase::Evaluation => self.rec_mut(id).namespace = Some(ns),
            ImportPhase::Defer => self.rec_mut(id).deferred_namespace = Some(ns),
        }
        let mut names = self.exported_names(id, &mut Vec::new());
        names.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        names.dedup();
        let deferred = phase == ImportPhase::Defer;
        for name in names {
            if deferred && name == "then" {
                continue;
            }
            let Resolved::Found(r) = self.resolve_export(id, &name, &mut Vec::new()) else { continue };
            let target = self.resolution_value(r)?;
            let getter = self.new_native_function_full(&format!("get {name}"), 0, namespace_get, None, vec![target], false);
            self.define_accessor_values(ns, name.as_str(), Some(Value::Object(getter)), None, ENUMERABLE);
        }
        let tag = if deferred { "Deferred Module" } else { "Module" };
        self.define_property(ns, PropertyKey::Symbol(SYM_TO_STRING_TAG), Value::str(tag), 0);
        self.obj_mut(ns).set_extensible(false);
        let object = self.obj_mut(ns);
        object.kind = ObjectKind::ModuleNamespace(deferred.then_some(id));
        if deferred {
            // JIT property guards use the key-set identity. A prior ordinary
            // object's absent property must never bypass module evaluation.
            object.props.use_dictionary_storage();
        }
        Ok(ns)
    }

    fn namespace_ordinary_key(&self, ns: ObjectId, key: &PropertyKey) -> bool {
        key.is_symbol() || matches!((&self.obj(ns).kind, key),
            (ObjectKind::ModuleNamespace(Some(_)), PropertyKey::String(name)) if name.eq_str("then"))
    }

    /// String-keyed access and enumeration make a deferred namespace ready.
    /// The special `then` key and symbol keys use ordinary object semantics.
    pub(crate) fn namespace_ensure_evaluated(&mut self, ns: ObjectId, key: Option<&PropertyKey>) -> JsResult<()> {
        let ObjectKind::ModuleNamespace(Some(module)) = self.obj(ns).kind else { return Ok(()) };
        if key.is_some_and(|key| self.namespace_ordinary_key(ns, key)) {
            return Ok(());
        }
        let root = self.rec(module).cycle_root.unwrap_or(module);
        match self.rec(root).status {
            ModuleStatus::Evaluated => return Ok(()),
            ModuleStatus::Errored => return Err(self.rec(root).error.clone().unwrap_or(Value::Undefined)),
            _ => {}
        }
        if !self.module_ready_for_sync_execution(module, &mut HashSet::new()) {
            return self.type_error("Deferred module has unfinished asynchronous evaluation or is already evaluating");
        }
        let completion = self.evaluate_module(module)?.as_object().expect("Evaluate returns a promise");
        match &self.obj(completion).kind {
            ObjectKind::Promise(p) if p.state == PromiseState::Rejected => Err(p.value.clone()),
            ObjectKind::Promise(p) if p.state == PromiseState::Fulfilled => Ok(()),
            _ => self.type_error("Deferred module evaluation did not settle synchronously"),
        }
    }

    /// [[GetOwnProperty]] of a namespace object: an export reads its
    /// binding (a ReferenceError in its TDZ) as a writable, enumerable,
    /// non-configurable data property.
    pub(crate) fn namespace_get_own(&mut self, ns: ObjectId, key: &PropertyKey) -> JsResult<Option<Property>> {
        self.namespace_ensure_evaluated(ns, Some(key))?;
        let Some(p) = self.obj(ns).props.get(key).cloned() else { return Ok(None) };
        if key.is_symbol() || !p.is_accessor() {
            return Ok(Some(p));
        }
        let v = match p.getter_cloned() {
            Some(g) => self.call(g, Value::Object(ns), &[])?,
            None => Value::Undefined,
        };
        Ok(Some(Property::data(v, WRITABLE | ENUMERABLE)))
    }

    /// [[DefineOwnProperty]] of a namespace object.
    pub(crate) fn namespace_define(&mut self, ns: ObjectId, key: PropertyKey, desc: crate::descriptor::PropDesc) -> JsResult<bool> {
        if self.namespace_ordinary_key(ns, &key) {
            return self.ordinary_define_own_pub(ns, key, desc);
        }
        let Some(cur) = self.namespace_get_own(ns, &key)? else { return Ok(false) };
        if desc.configurable == Some(true) || desc.enumerable == Some(false) || desc.is_accessor() || desc.writable == Some(false) {
            return Ok(false);
        }
        Ok(match &desc.value {
            Some(v) => self.same_value(v, &cur.value),
            None => true,
        })
    }

    // ------------------------------------------------------- import.meta

    /// The (lazily created) `import.meta` object of a module.
    pub fn import_meta(&mut self, id: ModuleId) -> ObjectId {
        if let Some(m) = self.rec(id).meta {
            return m;
        }
        let meta = self.new_object_with_proto(None);
        let url = self.rec(id).url.clone();
        self.define_property(meta, "url", Value::str(&url), ALL);
        self.rec_mut(id).meta = Some(meta);
        if let Some(mut hook) = self.modules.meta_hook.take() {
            hook(self, id, meta);
            if self.modules.meta_hook.is_none() {
                self.modules.meta_hook = Some(hook);
            }
        }
        meta
    }

    // --------------------------------------------------------- evaluation

    fn module_requests_resolved(&self, id: ModuleId) -> impl Iterator<Item = ModuleId> + '_ {
        let module = self.rec(id);
        module.requested.iter().filter_map(|specifier| module.resolved.get(specifier).copied())
    }

    fn module_evaluation_settled(&self, id: ModuleId) -> bool {
        let root = self.rec(id).cycle_root.unwrap_or(id);
        matches!(self.rec(root).status, ModuleStatus::Evaluated | ModuleStatus::Errored)
    }

    fn module_ready_for_sync_execution(&self, id: ModuleId, seen: &mut HashSet<ModuleId>) -> bool {
        if !seen.insert(id) || self.module_evaluation_settled(id) {
            return true;
        }
        let rec = self.rec(id);
        rec.status == ModuleStatus::Linked && !rec.has_tla &&
            self.module_requests_resolved(id).all(|dep| self.module_ready_for_sync_execution(dep, seen))
    }

    /// A defer edge evaluates the first asynchronous modules on each path.
    /// Their own evaluation already visits the necessary eager dependencies.
    fn gather_async_dependencies(&self, id: ModuleId, seen: &mut HashSet<ModuleId>, output: &mut Vec<ModuleId>) {
        if !seen.insert(id) || self.module_evaluation_settled(id) || self.rec(id).status == ModuleStatus::Evaluating {
            return;
        }
        if self.rec(id).has_tla {
            if !output.contains(&id) {
                output.push(id);
            }
            return;
        }
        for dep in self.module_requests_resolved(id) {
            self.gather_async_dependencies(dep, seen, output);
        }
    }

    fn module_evaluation_dependencies(&self, id: ModuleId) -> Vec<ModuleId> {
        let rec = self.rec(id);
        let mut deps = Vec::new();
        let mut deferred_seen = HashSet::new();
        for &(index, phase) in &rec.requests_by_phase {
            let Some(&dep) = rec.resolved.get(&rec.requested[index]) else { continue };
            match phase {
                ImportPhase::Defer => self.gather_async_dependencies(dep, &mut deferred_seen, &mut deps),
                ImportPhase::Evaluation if !deps.contains(&dep) => deps.push(dep),
                ImportPhase::Evaluation => {}
            }
        }
        deps
    }

    /// Evaluate() (§16.2.1.5.3.1) of a linked module graph. Returns a
    /// promise that settles when the module and all its dependencies
    /// finished (top-level `await` included); it is rejected with the
    /// evaluation error on failure.
    pub fn evaluate_module(&mut self, id: ModuleId) -> JsResult<Value> {
        let mut m = id;
        match self.rec(id).status {
            ModuleStatus::Unlinked | ModuleStatus::Linking => {
                let url = self.rec(id).url.clone();
                return Err(self.new_error("TypeError", &format!("Module '{url}' must be linked before evaluation")));
            }
            ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated | ModuleStatus::Errored => {
                if let Some(root) = self.rec(id).cycle_root {
                    m = root;
                }
            }
            _ => {}
        }
        if let Some(p) = self.rec(m).completion {
            return Ok(Value::Object(p));
        }
        let cap = self.completion_promise(m);
        let mut stack = Vec::new();
        match self.inner_module_evaluation(m, &mut stack, 0) {
            Err(e) => {
                for s in stack {
                    let rec = self.rec_mut(s);
                    rec.status = ModuleStatus::Errored;
                    rec.error = Some(e.clone());
                }
                self.reject_promise(cap, e);
            }
            Ok(_) => {
                if !self.rec(m).async_evaluation {
                    self.resolve_promise(cap, Value::Undefined);
                }
            }
        }
        Ok(Value::Object(cap))
    }

    /// The `[[TopLevelCapability]]` promise, created on demand (marked
    /// handled: hosts report module errors themselves).
    fn completion_promise(&mut self, id: ModuleId) -> ObjectId {
        if let Some(p) = self.rec(id).completion {
            return p;
        }
        let p = self.new_promise_object();
        if let ObjectKind::Promise(pd) = &mut self.obj_mut(p).kind {
            pd.handled = true;
        }
        self.rec_mut(id).completion = Some(p);
        p
    }

    /// InnerModuleEvaluation (§16.2.1.5.3.2): depth-first, with Tarjan's
    /// strongly connected components so a cycle completes as one unit.
    fn inner_module_evaluation(&mut self, id: ModuleId, stack: &mut Vec<ModuleId>, mut index: u32) -> Result<u32, Value> {
        match self.rec(id).status {
            ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated | ModuleStatus::Evaluating => return Ok(index),
            ModuleStatus::Errored => return Err(self.rec(id).error.clone().unwrap_or(Value::Undefined)),
            ModuleStatus::Unlinked | ModuleStatus::Linking | ModuleStatus::Linked => {}
        }
        {
            let rec = self.rec_mut(id);
            rec.status = ModuleStatus::Evaluating;
            rec.dfs_index = index;
            rec.dfs_ancestor = index;
            rec.pending_deps = 0;
        }
        index += 1;
        stack.push(id);
        let deps = self.module_evaluation_dependencies(id);
        for dep in deps {
            index = self.inner_module_evaluation(dep, stack, index)?;
            let mut required = dep;
            if self.rec(dep).status == ModuleStatus::Evaluating {
                let a = self.rec(dep).dfs_ancestor;
                let rec = self.rec_mut(id);
                rec.dfs_ancestor = rec.dfs_ancestor.min(a);
            } else {
                required = self.rec(dep).cycle_root.unwrap_or(dep);
                if self.rec(required).status == ModuleStatus::Errored {
                    return Err(self.rec(required).error.clone().unwrap_or(Value::Undefined));
                }
            }
            // Step 11.c.v: also for a module still on the stack.
            if self.rec(required).async_evaluation {
                self.rec_mut(id).pending_deps += 1;
                self.rec_mut(required).async_parents.push(id);
            }
        }
        if self.rec(id).pending_deps > 0 || self.rec(id).has_tla {
            self.modules.async_counter += 1;
            let order = self.modules.async_counter;
            let rec = self.rec_mut(id);
            rec.async_evaluation = true;
            rec.async_order = order;
            if rec.pending_deps == 0 {
                self.execute_async_module(id);
            }
        } else {
            self.execute_module_sync(id)?;
        }
        if self.rec(id).dfs_ancestor == self.rec(id).dfs_index {
            while let Some(r) = stack.pop() {
                let rec = self.rec_mut(r);
                rec.status = if rec.async_evaluation { ModuleStatus::EvaluatingAsync } else { ModuleStatus::Evaluated };
                rec.cycle_root = Some(id);
                if r == id {
                    break;
                }
            }
        }
        Ok(index)
    }

    /// ExecuteModule() of a module without top-level `await`: its body
    /// settles synchronously.
    fn execute_module_sync(&mut self, id: ModuleId) -> Result<(), Value> {
        let Some(body) = self.rec(id).body else { return Ok(()) };
        let promise = match self.call(Value::Object(body), Value::Undefined, &[]) {
            Ok(v) => match v.as_object() {
                Some(p) => p,
                None => return Ok(()),
            },
            Err(e) => return Err(e),
        };
        let (state, value) = match &self.obj(promise).kind {
            ObjectKind::Promise(pd) => (pd.state, pd.value.clone()),
            _ => (PromiseState::Fulfilled, Value::Undefined),
        };
        match state {
            PromiseState::Rejected => {
                self.forget_unhandled(promise);
                Err(value)
            }
            PromiseState::Fulfilled => Ok(()),
            PromiseState::Pending => {
                // Not expected without [[HasTLA]]; keep the error visible.
                perform_then_native(self, promise, ignore_settlement, on_async_rejected, Value::Number(id.0 as f64));
                Ok(())
            }
        }
    }

    /// ExecuteAsyncModule (§16.2.1.5.3.3).
    fn execute_async_module(&mut self, id: ModuleId) {
        let Some(body) = self.rec(id).body else {
            self.async_module_fulfilled(id);
            return;
        };
        match self.call(Value::Object(body), Value::Undefined, &[]) {
            Ok(v) => match v.as_object() {
                Some(p) => perform_then_native(self, p, on_async_fulfilled, on_async_rejected, Value::Number(id.0 as f64)),
                None => self.async_module_fulfilled(id),
            },
            Err(e) => self.async_module_rejected(id, e),
        }
    }

    /// GatherAvailableAncestors (§16.2.1.5.3.4).
    fn gather_available_ancestors(&mut self, id: ModuleId, exec: &mut Vec<ModuleId>) {
        for m in self.rec(id).async_parents.clone() {
            let root = self.rec(m).cycle_root.unwrap_or(m);
            if exec.contains(&m) || self.rec(root).status == ModuleStatus::Errored {
                continue;
            }
            let rec = self.rec_mut(m);
            if rec.pending_deps == 0 {
                continue;
            }
            rec.pending_deps -= 1;
            if rec.pending_deps == 0 {
                exec.push(m);
                if !self.rec(m).has_tla {
                    self.gather_available_ancestors(m, exec);
                }
            }
        }
    }

    /// AsyncModuleExecutionFulfilled (§16.2.1.5.3.5).
    fn async_module_fulfilled(&mut self, id: ModuleId) {
        if self.rec(id).status == ModuleStatus::Errored {
            return;
        }
        self.finish_module(id);
        let mut exec = Vec::new();
        self.gather_available_ancestors(id, &mut exec);
        exec.sort_by_key(|m| self.rec(*m).async_order);
        for m in exec {
            if self.rec(m).status == ModuleStatus::Errored {
                continue;
            }
            if self.rec(m).has_tla {
                self.execute_async_module(m);
            } else {
                match self.execute_module_sync(m) {
                    Err(e) => self.async_module_rejected(m, e),
                    Ok(()) => self.finish_module(m),
                }
            }
        }
    }

    /// AsyncModuleExecutionRejected (§16.2.1.5.3.6).
    fn async_module_rejected(&mut self, id: ModuleId, error: Value) {
        if self.rec(id).status == ModuleStatus::Errored {
            return;
        }
        {
            let rec = self.rec_mut(id);
            rec.status = ModuleStatus::Errored;
            rec.error = Some(error.clone());
            rec.async_evaluation = false;
        }
        if let Some(p) = self.rec(id).completion {
            self.reject_promise(p, error.clone());
        }
        for m in self.rec(id).async_parents.clone() {
            self.async_module_rejected(m, error.clone());
        }
    }

    /// An asynchronously evaluated module completed: EVALUATED, and its
    /// top-level capability (if any) is fulfilled.
    fn finish_module(&mut self, id: ModuleId) {
        let rec = self.rec_mut(id);
        rec.status = ModuleStatus::Evaluated;
        rec.async_evaluation = false;
        if let Some(p) = rec.completion {
            self.resolve_promise(p, Value::Undefined);
        }
    }

    /// Drop a rejection the module machinery handles from the unhandled list.
    fn forget_unhandled(&mut self, promise: ObjectId) {
        if let Some(pos) = self.unhandled_rejections.iter().rposition(|&p| p == promise) {
            self.unhandled_rejections.remove(pos);
        }
    }

    /// Compile, link and evaluate a top-level module (a `<script
    /// type=module>`). Link errors and synchronous evaluation errors are
    /// returned; errors after a top-level `await` are reported to the
    /// console. Returns the evaluation promise.
    pub fn run_module(&mut self, source: &str, url: &str) -> JsResult<Value> {
        let id = self.compile_module(source, url)?;
        self.run_compiled_module(id)
    }

    /// Run an entry record that the host has already put in its module map.
    /// Cycles can resolve to this record as soon as linking starts.
    pub fn run_compiled_module(&mut self, id: ModuleId) -> JsResult<Value> {
        self.link_module(id)?;
        self.run_linked_module(id)
    }

    /// The second half of [`Realm::run_compiled_module`], after
    /// [`Realm::link_module`].
    pub fn run_linked_module(&mut self, id: ModuleId) -> JsResult<Value> {
        let p = self.evaluate_module(id)?;
        if let V::Object(pid) = p.v() {
            let (state, value) = match &self.obj(pid).kind {
                ObjectKind::Promise(pd) => (pd.state, pd.value.clone()),
                _ => (PromiseState::Fulfilled, Value::Undefined),
            };
            match state {
                PromiseState::Rejected => return Err(value),
                PromiseState::Pending => {
                    let url = Value::str(self.module_url(id));
                    perform_then_native(self, pid, ignore_settlement, report_module_error, url)
                }
                PromiseState::Fulfilled => {}
            }
        }
        Ok(p)
    }

    // ----------------------------------------------------- dynamic import

    /// `import(specifier)` and `import.defer(specifier)` return a promise for the namespace. Loading
    /// happens in a job so the importing code continues first.
    pub(crate) fn start_dynamic_import(&mut self, specifier: Value, referrer: &str, options: Value, phase: ImportPhase) -> ObjectId {
        let promise = self.new_promise_object();
        // Converting the specifier and reading the options run script.
        let r = self.holding([&Value::Object(promise), &specifier, &options], |realm| {
            let s = realm.to_string(specifier.clone())?;
            Ok((s, realm.check_import_options(options.clone())?))
        });
        match r {
            Ok((s, ty)) => {
                let s = match ty {
                    Some(ty) => crate::value::JsStr::new(&module_request(&s.to_rust_string(), Some(&ty))),
                    None => s,
                };
                let deferred = Value::Bool(phase == ImportPhase::Defer);
                let job = self.new_native_function_full("", 0, dynamic_import_job, None, vec![Value::Object(promise), Value::String(s), Value::str(referrer), deferred], false);
                self.enqueue_callback(Value::Object(job), Value::Undefined, Vec::new());
            }
            Err(e) => self.reject_promise(promise, e),
        }
        promise
    }

    /// The options argument of `import()`: an object whose `with` is
    /// undefined or an object of string values (EvaluateImportCall).
    fn check_import_options(&mut self, options: Value) -> JsResult<Option<String>> {
        if options.is_undefined() {
            return Ok(None);
        }
        let V::Object(o) = options.v() else { return self.type_error("The second argument of import() must be an object") };
        let attrs = self.get(Value::Object(o), PropertyKey::str("with"))?;
        if attrs.is_undefined() {
            return Ok(None);
        }
        self.native_roots.push(attrs.clone());
        let V::Object(a) = attrs.v() else { return self.type_error("The 'with' option of import() must be an object") };
        let mut ty = None;
        for k in self.own_enumerable_string_keys(a)? {
            let is_type = matches!(&k, PropertyKey::String(name) if name.to_rust_string() == "type");
            let v = self.get(Value::Object(a), k)?;
            let V::String(v) = v.v() else {
                return self.type_error("Import attribute values must be strings");
            };
            if is_type {
                ty = Some(v.to_rust_string());
            }
        }
        Ok(ty)
    }

    /// Load and link a dynamic import, leaving evaluation to its phase.
    fn dynamic_import_load(&mut self, referrer: &str, specifier: &str) -> JsResult<ModuleId> {
        self.modules.dynamic_loads += 1;
        let r = self.load_imported_module(referrer, specifier).and_then(|id| self.link_module(id).map(|_| id));
        self.modules.dynamic_loads -= 1;
        r
    }

    fn dynamic_import_evaluate(&mut self, promise: ObjectId, id: ModuleId, deferred: bool) -> JsResult<()> {
        if !deferred {
            let completion = self.evaluate_module(id)?.as_object().expect("Evaluate returns a promise");
            let data = self.new_array_value(vec![Value::Object(promise), Value::Number(id.0 as f64)]);
            perform_then_native(self, completion, on_dynamic_fulfilled, on_dynamic_rejected, data);
            return Ok(());
        }
        let mut deps = Vec::new();
        self.gather_async_dependencies(id, &mut HashSet::new(), &mut deps);
        if deps.is_empty() {
            self.dynamic_import_finish(promise, id, ImportPhase::Defer);
            return Ok(());
        }
        let mut completions = Vec::with_capacity(deps.len());
        for dep in deps {
            completions.push(self.evaluate_module(dep)?.as_object().expect("Evaluate returns a promise"));
        }
        let data = self.new_array_value(vec![Value::Object(promise), Value::Number(id.0 as f64), Value::Number(completions.len() as f64)]);
        for completion in completions {
            perform_then_native(self, completion, on_deferred_dependency_fulfilled, on_dynamic_rejected, data.clone());
        }
        Ok(())
    }

    fn dynamic_import_finish(&mut self, promise: ObjectId, id: ModuleId, phase: ImportPhase) {
        match self.namespace_object(id, phase) {
            Ok(ns) => self.resolve_promise(promise, Value::Object(ns)),
            Err(error) => self.reject_promise(promise, error),
        }
    }
}

// ------------------------------------------------------------- natives

/// Namespace property getter: capture 0 is a binding reference or value.
fn namespace_get(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let target = capture(realm, 0);
    realm.read_import_slot(target)
}

fn on_async_fulfilled(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let id = captured_module(realm);
    realm.async_module_fulfilled(id);
    Ok(Value::Undefined)
}

fn on_async_rejected(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = captured_module(realm);
    realm.async_module_rejected(id, first_arg(args));
    Ok(Value::Undefined)
}

fn ignore_settlement(_realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    Ok(Value::Undefined)
}

/// Report a top-level module whose async evaluation failed.
fn report_module_error(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let url = capture(realm, 0);
    let url = url.as_str().map(|s| s.to_rust_string()).unwrap_or_default();
    let msg = realm.error_to_string(&first_arg(args));
    realm.console_emit("error", format!("Uncaught (in module) {msg} ({url})"));
    Ok(Value::Undefined)
}

/// Job running a dynamic import: captures (promise, specifier, referrer, deferred).
fn dynamic_import_job(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let Some(promise) = capture(realm, 0).as_object() else { return Ok(Value::Undefined) };
    let specifier = capture(realm, 1).as_str().map(|s| s.to_rust_string()).unwrap_or_default();
    let referrer = capture(realm, 2).as_str().map(|s| s.to_rust_string()).unwrap_or_default();
    let deferred = capture(realm, 3).truthy();
    if let (Some(waiter), Some(job)) = (realm.modules.import_waiter, realm.current_native()) {
        realm.modules.dynamic_loads += 1;
        let waits = waiter(realm, &referrer, &specifier, Value::Object(job));
        realm.modules.dynamic_loads -= 1;
        if waits {
            return Ok(Value::Undefined);
        }
    }
    let loaded = realm.dynamic_import_load(&referrer, &specifier);
    if let Err(error) = loaded.and_then(|id| realm.dynamic_import_evaluate(promise, id, deferred)) {
        realm.reject_promise(promise, error);
    }
    Ok(Value::Undefined)
}

/// The (promise, module id) pair captured by dynamic import reactions.
fn dynamic_data(realm: &mut Realm) -> Option<(ObjectId, ModuleId)> {
    let data = capture(realm, 0);
    let promise = realm.get(data.clone(), PropertyKey::index(0)).ok()?.as_object()?;
    let id = realm.get(data, PropertyKey::index(1)).ok()?.as_number()?;
    Some((promise, ModuleId(id as u32)))
}

fn on_dynamic_fulfilled(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    if let Some((promise, id)) = dynamic_data(realm) {
        realm.dynamic_import_finish(promise, id, ImportPhase::Evaluation);
    }
    Ok(Value::Undefined)
}

fn on_deferred_dependency_fulfilled(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    if let Some((promise, id)) = dynamic_data(realm) {
        if matches!(&realm.obj(promise).kind, ObjectKind::Promise(p) if p.state == PromiseState::Pending) {
            let data = capture(realm, 0);
            let key = PropertyKey::index(2);
            let remaining = realm.get(data.clone(), key.clone())?.as_number().expect("deferred imports track remaining dependencies");
            if remaining == 1.0 {
                realm.dynamic_import_finish(promise, id, ImportPhase::Defer);
            } else {
                realm.set(data, key, Value::Number(remaining - 1.0))?;
            }
        }
    }
    Ok(Value::Undefined)
}

fn on_dynamic_rejected(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some((promise, _)) = dynamic_data(realm) {
        realm.reject_promise(promise, first_arg(args));
    }
    Ok(Value::Undefined)
}
