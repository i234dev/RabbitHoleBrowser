//! Bytecode definitions for the stack VM.

use crate::ast::Pos;
use crate::value::{JsStr, Value};
use std::rc::Rc;

/// One instruction. Operands are inline; indices refer to the owning
/// [`FunctionCode`]'s constant / function tables.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    // --- constants & stack
    Const(u32),
    Undefined,
    Null,
    True,
    False,
    Empty,
    Pop,
    Dup,
    /// Duplicate the top two values (a b -> a b a b).
    Dup2,
    Swap,
    /// a b c -> b c a  (rotate the third value to the top)
    Rot3,
    /// a b c d -> b c d a
    Rot4,

    // --- variables
    /// Push frame register `r` (bindings never captured by closures).
    GetReg(u16),
    /// Like GetReg but throws a ReferenceError when the register is in its TDZ.
    GetRegChecked(u16),
    /// Pop into register `r`.
    SetReg(u16),
    /// Pop into register `r`, throwing if it is still in its TDZ.
    SetRegChecked(u16),
    GetLocal(u16, u16),
    /// Like GetLocal but throws a ReferenceError when the slot is in its TDZ.
    GetLocalChecked(u16, u16),
    SetLocal(u16, u16),
    /// Store without TDZ/const checks (declaration initialisation).
    InitLocal(u16, u16),
    /// Store with const check (slot flagged const at compile time → TypeError).
    SetLocalChecked(u16, u16),
    /// Read a module import binding: the slot holds a module binding
    /// reference (dereferenced live, with a TDZ check) or a namespace object.
    GetImport(u16, u16),
    /// (name const, inline cache)
    GetGlobal(u32, u32),
    SetGlobal(u32, u32),
    /// `typeof ident` for unresolved identifiers (no ReferenceError).
    TypeofGlobal(u32),
    /// Push whether global `consts[i]` is resolvable (declarative record
    /// or global object): strict `x = v` resolves `x` before `v` runs.
    HasGlobal(u32),
    /// GlobalDeclarationInstantiation's checks for the script's
    /// declarations (`FunctionTables::global_decls`), before any is made.
    GlobalDeclCheck,
    DeclareGlobalVar(u32),
    DeclareGlobalFunction(u32),
    /// (name, is_const)
    DeclareGlobalLex(u32, bool),
    InitGlobalLex(u32),
    /// Push a new declarative scope with n slots; second operand indexes
    /// `FunctionTables::block_names` (for error messages).
    PushScope(u16, u16),
    PopScope,
    /// Replace the current scope with a copy (per-iteration bindings).
    CopyScope,
    /// Mark slot as const (used by SetLocalChecked) — compile-time only; not an op.
    // --- properties
    /// (name const, inline cache)
    GetProp(u32, u32),
    SetProp(u32, u32),
    GetElem,
    SetElem,
    /// obj key -> obj value  (keeps obj for compound assignment)
    GetElemKeep,
    /// obj -> obj value
    GetPropKeep(u32, u32),
    /// obj -> method obj (`Dup; GetProp; Swap` fused for method calls)
    GetMethod(u32, u32),
    DeleteProp(u32),
    DeleteElem,
    /// Object literal helpers: obj value -> obj
    DefineProp(u32, u32),
    /// obj key value -> obj
    DefineElem,
    /// obj key fn -> obj  (also sets fn's home object)
    DefineMethod(u8),
    /// obj key fn -> obj
    DefineGetter(u8),
    DefineSetter(u8),
    /// obj src -> obj  (copy own enumerable props)
    CopyDataProps,
    /// Like CopyDataProps but excludes keys listed in an array: obj src excluded -> obj
    CopyDataPropsExcluding,
    /// Define `__proto__: value` in a literal: obj value -> obj
    SetProtoLiteral,
    /// Super references: `this` (checked), then for `super[k]` the key
    /// value, then `SuperBase` pushes the home object's prototype.
    SuperBase,
    /// this base -> value
    GetSuperProp(u32),
    /// this base value -> value
    SetSuperProp(u32),
    /// this key base -> value
    GetSuperElem,
    /// this key base value -> value
    SetSuperElem,
    /// home ... fn -> home ... fn: the function's [[HomeObject]] is the
    /// value `n` slots below it (static class elements).
    SetHome(u8),
    /// SuperCall in steps (spec order): f -> f parent (GetSuperConstructor)
    SuperCtor,
    /// f parent args... -> f result (IsConstructor check, Construct)
    SuperCallWith(u16),
    /// f parent argsarray -> f result
    SuperCallWithSpread,
    /// f result -> f result: BindThisValue on the frame (ReferenceError
    /// when already bound)
    BindThis,
    /// f result -> f result: BindThisValue on the `%this` slot of a
    /// derived constructor whose arrows / eval code call `super()`
    BindThisSlot(u16, u16),
    /// f result -> result: InitializeInstanceElements(result, f)
    InitFieldsOf,
    /// this base -> this base value
    GetSuperPropKeep(u32),
    /// this key base -> this propertykey base value
    GetSuperElemKeep,

    // --- calls
    /// func this args.. -> result; second operand: constant describing the
    /// callee for "is not a function" errors (`NO_DESC` when none).
    Call(u16, u32),
    /// func this argsArray -> result
    CallSpread,
    /// func args.. -> result
    New(u16),
    /// func argsArray -> result
    NewSpread,
    /// args.. -> result (derived constructor `super(...)`)
    SuperCall(u16),
    SuperCallSpread,
    /// Direct eval: func this args.. with special handling when func is the intrinsic eval
    CallEval(u16, u32),
    /// Direct eval with spread arguments: func this argsArray -> result
    CallEvalSpread,
    Return,
    Throw,
    /// Throw a ReferenceError/TypeError with a constant message: (kind, msg const)
    ThrowConst(u8, u32),

    // --- control flow
    Jump(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    /// Jump if top is null/undefined (pops) 
    JumpIfNullish(u32),
    /// Jump if top is not null/undefined (keeps value), else pops
    JumpIfNotNullishKeep(u32),
    /// Keep value and jump when falsy (for `&&`/`||`): peeks
    JumpIfFalseKeep(u32),
    JumpIfTrueKeep(u32),
    /// Jump if top is undefined (pops)
    JumpIfUndefined(u32),
    /// Jump if top is not undefined (pops)
    JumpIfNotUndefined(u32),
    /// Jump if the two top values are strictly equal (pops both)
    JumpIfStrictEq(u32),
    // --- operators
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    Eq,
    NotEq,
    StrictEq,
    StrictNotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    In,
    Instanceof,
    /// `with` lookup: pop an object, push whether the constant name is a
    /// property of it that `Symbol.unscopables` does not hide.
    WithHas(u32),
    /// `with` GetBindingValue: pop the object, push its property (HasProperty
    /// first: a missing one is undefined, or a ReferenceError in strict code).
    WithGet(u32),
    /// `with` SetMutableBinding: [obj v] -> [v] (HasProperty first: a missing
    /// one is a ReferenceError in strict code; then Set).
    WithSet(u32),
    /// Pop a value, push `ToObject(value)` (TypeError for null/undefined).
    ToObject,
    Neg,
    Plus,
    Not,
    BitNot,
    Typeof,
    Void,
    Inc,
    Dec,
    ToNumeric,
    ToString,
    ToPropertyKey,
    /// `#name in obj`: obj -> bool, with the private symbol in a local (depth, slot)
    PrivateIn(u16, u16),

    // --- literals
    NewObject,
    /// Create array from the top n values
    NewArray(u32),
    /// arr value -> arr
    ArrayPush,
    /// arr -> arr (push a hole)
    ArrayHole,
    /// arr iterable -> arr
    ArraySpread,
    /// Create regexp: (pattern const, flags const)
    NewRegExp(u32, u32),
    /// Get (cached) template strings array for site idx
    TemplateObject(u32),
    MakeClosure(u32),
    /// superclass(or Empty) -> ctor proto   ; operand: function index of constructor
    MakeClass(u32),
    /// ctor proto fn -> ctor proto ; attach instance field initializer fn
    SetClassFields,
    /// Create a new private-name symbol with the given description: -> symbol
    NewPrivateName(u32),
    /// Run instance field initializers for the current function's class on `this`
    InitFields,

    // --- this / function meta
    This,
    /// `this` in derived constructors (throws if uninitialized)
    ThisChecked,
    NewTarget,
    /// Push the `arguments` object (created lazily per frame)
    Arguments,
    /// `arguments.length` without an arguments object.
    ArgsLength,
    /// key -> `arguments[key]` without an arguments object.
    ArgsGet,
    /// Push the current function object
    Callee,
    ImportMeta,
    /// specifier options -> promise (`import(s, options)`)
    DynamicImportWith(crate::ast::ImportPhase),
    DynamicImport(crate::ast::ImportPhase),

    // --- iteration
    /// iterable -> iterator nextMethod
    GetIterator,
    /// iterable -> iterator nextMethod, for a loop or pattern that keeps
    /// both in registers used by nothing but the instructions below: an
    /// array whose iteration nobody can observe stays itself, with the next
    /// index (a number) for the method
    GetIteratorReg,
    /// (iter, next registers) -> value done(bool): one step of what
    /// `GetIteratorReg` gave
    IteratorNextReg(u16, u16),
    /// iterable -> asyncIterator nextMethod
    GetAsyncIterator,
    /// iterator next -> iterator next result_object
    IteratorNextResult,
    /// iterator next -> iterator next value done(bool)
    IteratorNext,
    /// iterator next -> (calls return() if present) 
    IteratorClose,
    /// obj -> keyIterator
    ForInStart,
    /// keyIterator -> keyIterator key done
    ForInNext,
    /// For destructuring: iterator next -> iterator next value   (undefined when done; marks done in next slot as Empty)
    IteratorStep,
    /// iterator next -> iterator next restArray
    IteratorRest,
    /// Close iterator only if not done: iterator next ->
    IteratorCloseIfNotDone,
    /// iter next -> (): IteratorClose for a throw completion (errors of
    /// `return` are ignored).
    IteratorCloseQuiet,

    // --- generators / async
    /// value -> received
    Yield,
    /// iterator next received -> iterator next result  (used by `yield*`)
    IteratorNextWith,
    /// value -> awaited
    Await,
    /// Async generator yield (awaits value first)
    AsyncYield,

    // --- private class elements (keys are private symbols)
    /// obj key -> value (TypeError when obj lacks the element)
    GetPrivate,
    /// obj key -> obj key value
    GetPrivateKeep,
    /// obj key value -> value
    SetPrivate,
    /// obj key value -> obj (PrivateFieldAdd: TypeError when present)
    DefinePrivate,
    /// obj template -> obj (PrivateMethodOrAccessorAdd of each element)
    CopyPrivate,
    /// proto -> template (moves proto's private methods/accessors out)
    TakePrivate,

    // --- array destructuring with the iterator in registers (iter, next;
    // `next` becomes empty once the iterator is done or failed)
    /// -> value (undefined once done)
    IteratorStepReg(u16, u16),
    /// -> array of the remaining values
    IteratorRestReg(u16, u16),
    /// Close the iterator unless done (errors propagate).
    IteratorCloseIfNotDoneReg(u16, u16),
    /// exception -> exception: close the iterator unless done, ignoring
    /// errors from `return` (abrupt destructuring).
    IteratorCloseOnThrow(u16, u16),

    // --- yield* (iter next received mode -> iter next out; the outcome
    // kind is left in `Realm::ystar`, tested with YStarIs)
    /// One step of the delegation for resumption `mode` (undefined/0 next,
    /// 1 throw, 2 return); the flag: async generator.
    YieldStarStep(bool),
    /// Async: check the awaited inner result.
    YieldStarCheck,
    /// -> whether the last yield* step's kind is `k`.
    YStarIs(u8),
    /// Yield an inner iterator result object as is (sync yield*).
    YieldRaw,
    /// -> the resumption mode (0 next, 1 throw, 2 return) of the yield just
    /// resumed (the resumed value is on the stack below).
    ResumeMode,

    /// -> whether the generator was just resumed by `return()` (the
    /// resumed value is then a return value; see `generator_resume_raw`)
    ResumeIsReturn,

    /// obj key -> obj key: TypeError when obj is null/undefined (before the
    /// key is converted: `null[k] += v` must not call `k.toString`).
    CheckCoercibleUnder,
    /// -> result of `delete name` for an unbound name (global property).
    DeleteGlobal(u32),

    // --- direct eval
    /// The next `CallEval` is call site `eval_sites[i]` of this function.
    EvalSite(u32),
    /// -> object holding the vars sloppy eval code declares in this function
    NewEvalVars,
    /// evalvars -> (defines var `consts[i]` = undefined unless present)
    DeclareEvalVar(u32),
    /// Global var `consts[i]` declared by eval code (SyntaxError when a
    /// global lexical declaration has the name).
    DeclareEvalGlobalVar(u32),
    /// Pop a function object: sloppy eval code's top-level function
    /// declaration in the global object (CreateGlobalFunctionBinding with
    /// a deletable binding).
    DeclareEvalGlobalFunction(u32),


    // --- register forms, produced by `regs::translate`. Operands are
    // absolute frame slots: the function's registers come first, then the
    // operand stack (the value at stack depth `d` lives in slot
    // `nregs + d`). Constants are `u16`/`u32` constant-table indices.
    /// `d = s` with GetReg semantics (an uninitialized slot reads as undefined).
    Mov(u16, u16),
    /// `d = s` copying the raw value.
    MovRaw(u16, u16),
    /// `d = constant`
    LoadK(u16, u32),
    /// `d = s`, throwing the TDZ ReferenceError when register `s` is uninitialized.
    MovChecked(u16, u16),
    /// Throw the TDZ ReferenceError when register `r` is uninitialized.
    CheckInit(u16),
    /// `d = a OP b` (operands: d, a, b)
    AddRR(u16, u16, u16),
    SubRR(u16, u16, u16),
    MulRR(u16, u16, u16),
    DivRR(u16, u16, u16),
    ModRR(u16, u16, u16),
    /// `d = a OP const`
    AddRK(u16, u16, u16),
    SubRK(u16, u16, u16),
    MulRK(u16, u16, u16),
    DivRK(u16, u16, u16),
    ModRK(u16, u16, u16),
    /// Other binary operators by `BIN_OPS` index: (op, d, a, b) / (op, d, a, const)
    BinRR(u8, u16, u16, u16),
    BinRK(u8, u16, u16, u16),
    /// Comparisons by `CMP_OPS` index, boolean result: (op, d, a, b) / (op, d, a, const)
    CmpRR(u8, u16, u16, u16),
    CmpRK(u8, u16, u16, u16),
    /// Fused compare-and-branch: jump to the target unless `a OP b`.
    JumpUnlessLtRR(u16, u16, u32),
    JumpUnlessLtEqRR(u16, u16, u32),
    JumpUnlessGtRR(u16, u16, u32),
    JumpUnlessGtEqRR(u16, u16, u32),
    JumpUnlessLtRK(u16, u16, u32),
    JumpUnlessLtEqRK(u16, u16, u32),
    JumpUnlessGtRK(u16, u16, u32),
    JumpUnlessGtEqRK(u16, u16, u32),
    /// Loop latch `r++; if (r < b) goto t` (see `regs::fuse_loop_latches`):
    /// replaces an `IncR(r, r)` followed by `JumpIfLtRR(r, b, t)`, which
    /// stays in place as the loop's entry test.
    IncJumpIfLtRR(u16, u16, u32),
    /// `r++; if (r < k) goto t` (with `JumpIfLtRK`).
    IncJumpIfLtRK(u16, u16, u32),
    /// Fused compare-and-branch: jump to the target when `a OP b`.
    JumpIfLtRR(u16, u16, u32),
    JumpIfLtEqRR(u16, u16, u32),
    JumpIfGtRR(u16, u16, u32),
    JumpIfGtEqRR(u16, u16, u32),
    JumpIfLtRK(u16, u16, u32),
    JumpIfLtEqRK(u16, u16, u32),
    JumpIfGtRK(u16, u16, u32),
    JumpIfGtEqRK(u16, u16, u32),
    /// Jump when `a === b` / `a !== b`.
    JumpIfStrictEqRR(u16, u16, u32),
    JumpIfStrictNotEqRR(u16, u16, u32),
    JumpIfStrictEqRK(u16, u16, u32),
    JumpIfStrictNotEqRK(u16, u16, u32),
    /// Conditional jumps on a slot (the slot is not consumed).
    JumpIfTrueR(u16, u32),
    JumpIfFalseR(u16, u32),
    JumpIfNullishR(u16, u32),
    JumpIfNotNullishR(u16, u32),
    JumpIfUndefinedR(u16, u32),
    JumpIfNotUndefinedR(u16, u32),
    /// Unary operators: (d, s)
    NotR(u16, u16),
    IncR(u16, u16),
    DecR(u16, u16),
    ToNumericR(u16, u16),
    /// Other unary operators by `UN_OPS` index: (op, d, s)
    UnR(u8, u16, u16),
    /// `d = this`
    LoadThis(u16),
    /// (d, obj, inline cache); the key is `FunctionCode::ic_keys[ic]`.
    GetPropR(u16, u16, u32),
    /// (obj, value, inline cache)
    SetPropR(u16, u16, u32),
    /// Object literal data property: (obj, value, inline cache)
    DefinePropR(u16, u16, u32),
    /// (d, obj, key)
    GetElemR(u16, u16, u16),
    /// (obj, key, value)
    SetElemR(u16, u16, u16),
    /// (d, inline cache) / (value, inline cache)
    GetGlobalR(u16, u32),
    SetGlobalR(u16, u32),
    /// (d, scope depth, slot) / (value, scope depth, slot)
    GetLocalR(u16, u16, u16),
    SetLocalR(u16, u16, u16),
    /// Call with the callee at slot `base`, `this` at `base + 1` and the
    /// arguments after it; the result goes to `base`. (base, argc, call
    /// site cache index or [`NO_CALL_IC`], desc)
    CallR(u16, u16, u16, u32),
    /// Construct with the callee at `base` and the arguments after it. (base, argc)
    NewR(u16, u16),
    ReturnR(u16),
    StoreCompletionR(u16),

    // --- misc
    /// Script completion value tracking: value ->
    StoreCompletion,
    /// -> completion value
    LoadCompletion,
    Debugger,
    Nop,
}

/// Inline cache record of one property or global access site (see `ic.rs`).
/// `repr(C)`: native code reads it (field offsets in `jit::emit`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[repr(C)]
pub struct PropIc {
    pub kind: u8,
    pub shape: u32,
    pub slot: u32,
    pub holder: u32,
    pub holder_shape: u32,
    pub mid: u32,
    pub mid_shape: u32,
}

/// Binary operators of `BinRR` / `BinRK`, by index.
pub const BIN_OPS: [Op; 12] = [Op::Add, Op::Sub, Op::Mul, Op::Div, Op::Mod, Op::BitAnd, Op::BitOr, Op::BitXor, Op::Shl, Op::Shr, Op::UShr, Op::Exp];

/// Comparison operators of `CmpRR` / `CmpRK`, by index.
pub const CMP_OPS: [Op; 8] = [Op::Lt, Op::LtEq, Op::Gt, Op::GtEq, Op::StrictEq, Op::StrictNotEq, Op::Eq, Op::NotEq];

/// Unary operators of `UnR`, by index.
pub const UN_OPS: [Op; 6] = [Op::Neg, Op::Plus, Op::BitNot, Op::Typeof, Op::ToString, Op::ToPropertyKey];


/// `Call` without a callee description.
pub const NO_DESC: u32 = u32::MAX;

/// `CallR` without a call site cache (more sites than indices).
pub const NO_CALL_IC: u16 = u16::MAX;

/// Call site cache: the closure last called from a `CallR` site and what
/// its frame needs, valid while that closure cannot have been freed (no
/// collection since: object ids are only reused after a sweep).
#[derive(Debug, Clone, Copy)]
pub struct CallIc {
    /// Value bits of the callee (0: empty).
    pub callee: u64,
    /// `Heap::collections` when filled.
    pub epoch: u32,
    /// The closure's scope (`u32::MAX`: none).
    pub scope: u32,
    /// The closure's compiled code (owned by the closure).
    pub code: *const FunctionCode,
    /// Strict mode code (no `this` coercion).
    pub strict: bool,
}

impl Default for CallIc {
    fn default() -> Self {
        CallIc { callee: 0, epoch: 0, scope: u32::MAX, code: std::ptr::null(), strict: false }
    }
}

/// Location of a parameter-like binding: frame register or function scope slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarLoc {
    Reg(u16),
    Slot(u16),
}

/// Exception handler table entry: protects `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Handler {
    pub start: u32,
    pub end: u32,
    pub target: u32,
    /// Operand stack depth (above the registers) to restore before pushing the exception.
    pub stack_depth: u32,
    /// Scope depth (number of PushScope above function scope) to restore.
    pub scope_depth: u32,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CodeFlags {
    pub is_arrow: bool,
    pub is_async: bool,
    pub is_generator: bool,
    pub is_strict: bool,
    pub uses_arguments: bool,
    pub uses_this: bool,
    pub is_class_constructor: bool,
    pub is_derived: bool,
    pub is_method: bool,
    pub has_simple_params: bool,
    /// Script top level (vars become globals)
    pub is_script: bool,
    pub is_field_init: bool,
    /// `arguments.length` / `arguments[i]` reads are compiled to
    /// `ArgsLength` / `ArgsGet`: the frame keeps the actual arguments.
    pub args_direct: bool,
}

/// Tables that only exist for compiled code. Lazy functions share an
/// empty set. Keep the interpreter's hot fields and all JIT offsets on
/// `FunctionCode` itself.
#[derive(Debug, Default)]
pub struct FunctionTables {
    /// Source position of each op (parallel to `ops`).
    pub positions: Vec<Pos>,
    pub functions: Vec<Rc<FunctionCode>>,
    pub handlers: Vec<Handler>,
    /// Name of each register (TDZ error messages).
    pub reg_names: Vec<JsStr>,
    /// A script's top-level declarations (see `Op::GlobalDeclCheck`).
    pub global_decls: Option<Box<GlobalDecls>>,
    /// Names of each slot (debugging).
    pub slot_names: Vec<JsStr>,
    /// Slot names of each block scope pushed by `PushScope`.
    pub block_names: Vec<Rc<Vec<JsStr>>>,
    /// Template literal sites: (cooked strings, raw strings)
    pub templates: Vec<(Vec<Option<JsStr>>, Vec<JsStr>)>,
    /// Operand stack depth before each instruction: stack instructions
    /// find their operands at slot `nregs + depth - 1` downwards.
    pub depths: Vec<u16>,
    /// Direct `eval` call sites (see `Op::EvalSite`).
    pub eval_sites: Vec<Rc<crate::compiler::EvalSite>>,
}

/// Preserve read-only field access for bytecode consumers. A compiled
/// function is a separate allocation and never changes a lazy stub.
impl std::ops::Deref for FunctionCode {
    type Target = FunctionTables;
    #[inline]
    fn deref(&self) -> &FunctionTables {
        &self.tables
    }
}

/// Compiled function.
#[derive(Debug)]
pub struct FunctionCode {
    pub(crate) tables: Rc<FunctionTables>,
    pub name: JsStr,
    pub ops: Vec<Op>,
    pub constants: Vec<Value>,
    /// Number of formal parameters (for `length`).
    pub param_count: u32,
    /// Slots in the function's own scope object (0: no scope object is
    /// created and the frame runs in the closure's scope).
    pub scope_slots: u32,
    /// Frame registers (non-captured locals and temporaries).
    pub nregs: u32,
    /// Location of each positional parameter, in order.
    pub param_locs: Vec<VarLoc>,
    /// Sloppy functions with a simple parameter list that use `arguments`:
    /// the parameter binding argument `i` aliases (`None`: a name repeated
    /// later in the list). Parameters an arguments object may map live in
    /// the function scope (`VarLoc::Slot`).
    pub arg_map: Option<Box<[Option<VarLoc>]>>,
    /// Derived constructors whose arrows or eval code use `this` or call
    /// `super()`: the function-scope slot of the `this` binding (the
    /// frame's `this` is synchronised from it when constructing returns).
    pub this_slot: Option<u16>,
    /// Binding receiving the rest parameter array, if any.
    pub rest_loc: Option<VarLoc>,
    /// Binding holding the `arguments` object, if used.
    pub arguments_loc: Option<VarLoc>,
    /// Binding holding a named function expression's self binding.
    pub self_loc: Option<VarLoc>,
    pub flags: CodeFlags,
    /// What the call fast paths need to know, decided once when the
    /// function is compiled (`CALL_*` bits; 0 for lazy code).
    pub call_flags: u8,
    /// Source text for `Function.prototype.toString`.
    pub source: Option<std::sync::Arc<str>>,
    /// Byte range of this function's text in `source`.
    pub source_span: Option<(u32, u32)>,
    /// Name of the script, and, by the identity of this allocation, its
    /// load: one parse, or one fresh copy of cached code, shares one `Rc`
    /// with every function compiled from it (also lazily, after a flush or
    /// a reparse), and no other load does. Tagged-template sites are keyed by
    /// its address (`Realm::template_cache`): never replace a function's
    /// `filename` with another allocation (interning, an "anonymous" fallback).
    pub filename: Rc<str>,
    /// Module this code belongs to (`None` for classic scripts / eval).
    pub module: Option<u32>,
    /// Inline caches of the property / global instructions.
    pub ics: Box<[std::cell::Cell<PropIc>]>,
    /// Call site caches of the `CallR` instructions.
    pub call_ics: Box<[std::cell::Cell<CallIc>]>,
    /// Key constant of each inline cache (register-form instructions
    /// carry only the cache index).
    pub ic_keys: Box<[u32]>,
    /// Maximum operand stack depth (frames have `nregs + max_depth` slots).
    pub max_depth: u32,
    /// Set for a function not compiled yet (see `compiler::compile_lazy`);
    /// only the name, flags, parameter count and source are meaningful.
    pub lazy: Option<Box<crate::compiler::LazyCode>>,
    /// The compiled code of a lazy function while some closure keeps it
    /// (the closures own it; when the last one lets go, or code flushing
    /// puts them back on this lazy function, the next call compiles again).
    pub compiled: std::cell::RefCell<std::rc::Weak<FunctionCode>>,
    /// For a lazy function whose code is shared with fresh copies of its
    /// owner (see `LazyCode::shared`): that compilation, kept for the copies.
    pub shared_code: std::cell::OnceCell<Rc<FunctionCode>>,
    /// For compiled code made from a lazy function: that function, which
    /// code flushing puts closures back on.
    pub origin: std::cell::OnceCell<Rc<FunctionCode>>,
    /// Baseline compiler state (hotness counter, native code).
    pub jit: JitSlot,
    /// Index of the realm the code was compiled for (see
    /// `Realm::current_realm`): its frames run in that realm.
    pub realm: std::cell::Cell<u16>,
    /// `Heap::collections` when a frame last started running this code (or
    /// when it was compiled): how long ago it ran, for flushing cold code.
    pub last_run: std::cell::Cell<u32>,
}

/// Names a script declares in the global environment.
#[derive(Debug, Default, Clone)]
pub struct GlobalDecls {
    /// `let` / `const` / `class`.
    pub lex: Vec<JsStr>,
    /// `var` names that are not also function names.
    pub vars: Vec<JsStr>,
    /// Top-level function declarations (last declaration wins).
    pub funcs: Vec<JsStr>,
}

/// Per-function state of the baseline compiler (empty without the `jit`
/// feature).
#[derive(Default)]
pub struct JitSlot {
    #[cfg(feature = "jit")]
    pub(crate) s: crate::jit::Slot,
}

impl std::fmt::Debug for JitSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JitSlot")
    }
}

/// `call_flags`: a plain function — not a generator, async function or
/// class constructor, no `arguments` object, no rest parameter — whose
/// frame can be built straight from the caller's slots.
pub const CALL_PLAIN: u8 = 1;
/// `call_flags`: positional parameter `i` lives in register `i` (one copy
/// of the arguments sets them all).
pub const CALL_PARAMS_IN_REGS: u8 = 2;
/// `call_flags`: `new` can build the frame directly (plain, and not an
/// arrow, method or derived constructor).
pub const CALL_PLAIN_CONSTRUCT: u8 = 4;
/// `call_flags`: the function keeps its actual arguments below its frame
/// (`args_direct`).
pub const CALL_ARGS_DIRECT: u8 = 8;
/// `call_flags`: strict mode (no `this` coercion).
pub const CALL_STRICT: u8 = 16;
/// `call_flags`: an arrow function (lexical `this` / `new.target`).
pub const CALL_ARROW: u8 = 32;
/// `call_flags`: plain, parameters in registers, no scope object, no self
/// binding and no kept arguments: the frame is just registers.
pub const CALL_SIMPLE: u8 = 64;
/// `call_flags`: a class constructor without `arguments` object or rest
/// parameter: `new` and `super()` push its frame directly (calls throw).
pub const CALL_CLASS_CONSTRUCT: u8 = 128;

impl FunctionCode {
    /// Whether native code was generated for this function.
    #[inline]
    pub fn has_native_code(&self) -> bool {
        #[cfg(feature = "jit")]
        {
            self.jit.s.entry.get() != 0 || self.jit.s.code.get().is_some()
        }
        #[cfg(not(feature = "jit"))]
        {
            false
        }
    }

    /// The compiled code of this lazy function, if a closure still keeps it.
    #[inline]
    pub fn compiled_code(&self) -> Option<Rc<FunctionCode>> {
        self.compiled.borrow().upgrade()
    }

    /// Remember `code` as this lazy function's compiled code (weakly: the
    /// closures running it own it) and `self` as its origin.
    pub fn set_compiled(self: &Rc<Self>, code: &Rc<FunctionCode>) {
        *self.compiled.borrow_mut() = Rc::downgrade(code);
        let _ = code.origin.set(self.clone());
    }

    /// A copy of `code` and of every function nested in it without what
    /// running it filled in: empty inline caches, no native code, no
    /// compiled lazy functions. Lazy functions of the copy compile through
    /// the original (see `LazyCode::shared`): the bytecode of a function
    /// is compiled once and copied for every copy that runs it. The
    /// original may have run (its caches are left out).
    ///
    /// Compiled code holds no heap references (its constants are strings
    /// and numbers), only caches tied to the heap that ran it, so a copy
    /// can run in another realm or heap of the same thread.
    pub fn fresh_copy(code: &Rc<FunctionCode>) -> Rc<FunctionCode> {
        // The copy's own file name allocation tells its load apart from others
        // of the same source (tagged-template sites, see `Realm::template_cache`).
        let file: Rc<str> = Rc::from(&*code.filename);
        FunctionCode::fresh_copy_in(code, &file)
    }

    /// [`FunctionCode::fresh_copy`] for the load whose file name is `filename`
    /// (a lazy function of a copy compiles into that copy's load).
    pub fn fresh_copy_in(code: &Rc<FunctionCode>, filename: &Rc<str>) -> Rc<FunctionCode> {
        let c = &**code;
        let lazy = c.lazy.as_ref().map(|l| Box::new(l.shared_with(code)));
        Rc::new(FunctionCode {
            tables: if c.lazy.is_some() {
                c.tables.clone()
            } else {
                Rc::new(FunctionTables {
                    positions: c.positions.clone(),
                    functions: c.functions.iter().map(|f| FunctionCode::fresh_copy_in(f, filename)).collect(),
                    handlers: c.handlers.clone(),
                    reg_names: c.reg_names.clone(),
                    global_decls: c.global_decls.clone(),
                    slot_names: c.slot_names.clone(),
                    block_names: c.block_names.clone(),
                    templates: c.templates.clone(),
                    depths: c.depths.clone(),
                    eval_sites: c.eval_sites.clone(),
                })
            },
            name: c.name.clone(),
            ops: c.ops.clone(),
            constants: c.constants.clone(),
            param_count: c.param_count,
            scope_slots: c.scope_slots,
            nregs: c.nregs,
            param_locs: c.param_locs.clone(),
            arg_map: c.arg_map.clone(),
            this_slot: c.this_slot,
            rest_loc: c.rest_loc,
            arguments_loc: c.arguments_loc,
            self_loc: c.self_loc,
            flags: c.flags,
            call_flags: c.call_flags,
            ics: (0..c.ics.len()).map(|_| std::cell::Cell::new(PropIc::default())).collect(),
            call_ics: (0..c.call_ics.len()).map(|_| std::cell::Cell::new(CallIc::default())).collect(),
            ic_keys: c.ic_keys.clone(),
            max_depth: c.max_depth,
            lazy,
            compiled: Default::default(),
            shared_code: Default::default(),
            origin: Default::default(),
            jit: Default::default(),
            source: c.source.clone(),
            source_span: c.source_span,
            filename: filename.clone(),
            module: c.module,
            realm: std::cell::Cell::new(c.realm.get()),
            last_run: std::cell::Cell::new(0),
        })
    }

    /// Assign the code and every function nested in it to `realm`.
    pub fn set_realm(&self, realm: u16) {
        self.realm.set(realm);
        for f in &self.functions {
            f.set_realm(realm);
        }
    }

    /// Compute [`FunctionCode::call_flags`] from the compiled code.
    pub fn compute_call_flags(&self) -> u8 {
        if self.lazy.is_some() {
            return 0;
        }
        let f = &self.flags;
        let mut out = 0;
        let frame_only = !f.is_generator && !f.is_async && self.arguments_loc.is_none() && self.rest_loc.is_none();
        let plain = frame_only && !f.is_class_constructor;
        if frame_only && f.is_class_constructor && !f.is_arrow {
            out |= CALL_CLASS_CONSTRUCT;
        }
        if plain {
            out |= CALL_PLAIN;
            if !f.is_arrow && !f.is_method && !f.is_derived {
                out |= CALL_PLAIN_CONSTRUCT;
            }
        }
        if self.param_locs.iter().enumerate().all(|(i, l)| *l == VarLoc::Reg(i as u16)) && (self.param_locs.len() as u32) <= self.nregs {
            out |= CALL_PARAMS_IN_REGS;
        }
        if f.args_direct {
            out |= CALL_ARGS_DIRECT;
        }
        if f.is_strict {
            out |= CALL_STRICT;
        }
        if f.is_arrow {
            out |= CALL_ARROW;
        }
        if out & (CALL_PLAIN | CALL_PARAMS_IN_REGS | CALL_ARGS_DIRECT) == CALL_PLAIN | CALL_PARAMS_IN_REGS && self.scope_slots == 0 && self.self_loc.is_none() {
            out |= CALL_SIMPLE;
        }
        out
    }

    /// Number of value slots of a frame running this code.
    #[inline]
    pub fn frame_size(&self) -> usize {
        self.nregs as usize + self.max_depth as usize
    }

    pub fn position_at(&self, pc: usize) -> Pos {
        self.positions.get(pc.min(self.positions.len().saturating_sub(1))).copied().unwrap_or_default()
    }
}

impl Op {
    /// Branch target of a jump instruction.
    pub fn jump_target(&self) -> Option<u32> {
        match *self {
            Op::Jump(t)
            | Op::JumpIfFalse(t)
            | Op::JumpIfTrue(t)
            | Op::JumpIfNullish(t)
            | Op::JumpIfNotNullishKeep(t)
            | Op::JumpIfFalseKeep(t)
            | Op::JumpIfTrueKeep(t)
            | Op::JumpIfUndefined(t)
            | Op::JumpIfNotUndefined(t)
            | Op::JumpIfStrictEq(t)
            | Op::JumpUnlessLtRR(_, _, t)
            | Op::JumpUnlessLtEqRR(_, _, t)
            | Op::JumpUnlessGtRR(_, _, t)
            | Op::JumpUnlessGtEqRR(_, _, t)
            | Op::JumpUnlessLtRK(_, _, t)
            | Op::JumpUnlessLtEqRK(_, _, t)
            | Op::JumpUnlessGtRK(_, _, t)
            | Op::JumpUnlessGtEqRK(_, _, t)
            | Op::IncJumpIfLtRR(_, _, t)
            | Op::IncJumpIfLtRK(_, _, t)
            | Op::JumpIfLtRR(_, _, t)
            | Op::JumpIfLtEqRR(_, _, t)
            | Op::JumpIfGtRR(_, _, t)
            | Op::JumpIfGtEqRR(_, _, t)
            | Op::JumpIfLtRK(_, _, t)
            | Op::JumpIfLtEqRK(_, _, t)
            | Op::JumpIfGtRK(_, _, t)
            | Op::JumpIfGtEqRK(_, _, t)
            | Op::JumpIfStrictEqRR(_, _, t)
            | Op::JumpIfStrictNotEqRR(_, _, t)
            | Op::JumpIfStrictEqRK(_, _, t)
            | Op::JumpIfStrictNotEqRK(_, _, t)
            | Op::JumpIfTrueR(_, t)
            | Op::JumpIfFalseR(_, t)
            | Op::JumpIfNullishR(_, t)
            | Op::JumpIfNotNullishR(_, t)
            | Op::JumpIfUndefinedR(_, t)
            | Op::JumpIfNotUndefinedR(_, t) => Some(t),
            _ => None,
        }
    }

    /// The same jump with another target.
    pub fn with_target(self, t: u32) -> Op {
        match self {
            Op::Jump(_) => Op::Jump(t),
            Op::JumpIfFalse(_) => Op::JumpIfFalse(t),
            Op::JumpIfTrue(_) => Op::JumpIfTrue(t),
            Op::JumpIfNullish(_) => Op::JumpIfNullish(t),
            Op::JumpIfNotNullishKeep(_) => Op::JumpIfNotNullishKeep(t),
            Op::JumpIfFalseKeep(_) => Op::JumpIfFalseKeep(t),
            Op::JumpIfTrueKeep(_) => Op::JumpIfTrueKeep(t),
            Op::JumpIfUndefined(_) => Op::JumpIfUndefined(t),
            Op::JumpIfNotUndefined(_) => Op::JumpIfNotUndefined(t),
            Op::JumpIfStrictEq(_) => Op::JumpIfStrictEq(t),
            Op::JumpUnlessLtRR(a, b, _) => Op::JumpUnlessLtRR(a, b, t),
            Op::JumpUnlessLtEqRR(a, b, _) => Op::JumpUnlessLtEqRR(a, b, t),
            Op::JumpUnlessGtRR(a, b, _) => Op::JumpUnlessGtRR(a, b, t),
            Op::JumpUnlessGtEqRR(a, b, _) => Op::JumpUnlessGtEqRR(a, b, t),
            Op::JumpUnlessLtRK(a, b, _) => Op::JumpUnlessLtRK(a, b, t),
            Op::JumpUnlessLtEqRK(a, b, _) => Op::JumpUnlessLtEqRK(a, b, t),
            Op::JumpUnlessGtRK(a, b, _) => Op::JumpUnlessGtRK(a, b, t),
            Op::JumpUnlessGtEqRK(a, b, _) => Op::JumpUnlessGtEqRK(a, b, t),
            Op::IncJumpIfLtRR(a, b, _) => Op::IncJumpIfLtRR(a, b, t),
            Op::IncJumpIfLtRK(a, b, _) => Op::IncJumpIfLtRK(a, b, t),
            Op::JumpIfLtRR(a, b, _) => Op::JumpIfLtRR(a, b, t),
            Op::JumpIfLtEqRR(a, b, _) => Op::JumpIfLtEqRR(a, b, t),
            Op::JumpIfGtRR(a, b, _) => Op::JumpIfGtRR(a, b, t),
            Op::JumpIfGtEqRR(a, b, _) => Op::JumpIfGtEqRR(a, b, t),
            Op::JumpIfLtRK(a, b, _) => Op::JumpIfLtRK(a, b, t),
            Op::JumpIfLtEqRK(a, b, _) => Op::JumpIfLtEqRK(a, b, t),
            Op::JumpIfGtRK(a, b, _) => Op::JumpIfGtRK(a, b, t),
            Op::JumpIfGtEqRK(a, b, _) => Op::JumpIfGtEqRK(a, b, t),
            Op::JumpIfStrictEqRR(a, b, _) => Op::JumpIfStrictEqRR(a, b, t),
            Op::JumpIfStrictNotEqRR(a, b, _) => Op::JumpIfStrictNotEqRR(a, b, t),
            Op::JumpIfStrictEqRK(a, b, _) => Op::JumpIfStrictEqRK(a, b, t),
            Op::JumpIfStrictNotEqRK(a, b, _) => Op::JumpIfStrictNotEqRK(a, b, t),
            Op::JumpIfTrueR(s, _) => Op::JumpIfTrueR(s, t),
            Op::JumpIfFalseR(s, _) => Op::JumpIfFalseR(s, t),
            Op::JumpIfNullishR(s, _) => Op::JumpIfNullishR(s, t),
            Op::JumpIfNotNullishR(s, _) => Op::JumpIfNotNullishR(s, t),
            Op::JumpIfUndefinedR(s, _) => Op::JumpIfUndefinedR(s, t),
            Op::JumpIfNotUndefinedR(s, _) => Op::JumpIfNotUndefinedR(s, t),
            other => other,
        }
    }
}


impl Op {
    /// Operand stack effect `(pops, pushes)` of a stack instruction (for a
    /// conditional jump: on the fall-through edge; see `taken_effect`).
    pub fn stack_effect(&self) -> (u32, u32) {
        use Op::*;
        match *self {
            Const(_) | Undefined | Null | True | False | Empty => (0, 1),
            Pop => (1, 0),
            Dup => (1, 2),
            Dup2 => (2, 4),
            Swap => (2, 2),
            Rot3 => (3, 3),
            Rot4 => (4, 4),
            GetReg(_) | GetRegChecked(_) => (0, 1),
            SetReg(_) | SetRegChecked(_) => (1, 0),
            GetLocal(..) | GetLocalChecked(..) | GetImport(..) => (0, 1),
            SetLocal(..) | InitLocal(..) | SetLocalChecked(..) => (1, 0),
            GetGlobal(..) | TypeofGlobal(_) | HasGlobal(_) => (0, 1),
            SetGlobal(..) | DeclareGlobalFunction(_) | InitGlobalLex(_) => (1, 0),
            DeclareGlobalVar(_) | DeclareGlobalLex(..) | GlobalDeclCheck => (0, 0),
            PushScope(..) | PopScope | CopyScope => (0, 0),
            GetProp(..) => (1, 1),
            SetProp(..) => (2, 1),
            GetElem => (2, 1),
            SetElem => (3, 1),
            GetElemKeep => (2, 3),
            GetPropKeep(..) | GetMethod(..) => (1, 2),
            DeleteProp(_) => (1, 1),
            DeleteElem => (2, 1),
            DefineProp(..) => (2, 1),
            DefineElem | DefineMethod(_) | DefineGetter(_) | DefineSetter(_) => (3, 1),
            CopyDataProps => (2, 1),
            CopyDataPropsExcluding => (3, 1),
            SetProtoLiteral => (2, 1),
            SuperBase => (0, 1),
            SuperCtor => (1, 2),
            SuperCallWith(argc) => (argc as u32 + 2, 2),
            SuperCallWithSpread => (3, 2),
            BindThis | BindThisSlot(..) => (2, 2),
            InitFieldsOf => (2, 1),
            SetHome(n) => (n as u32 + 1, n as u32 + 1),
            GetSuperProp(_) => (2, 1),
            SetSuperProp(_) | GetSuperElem => (3, 1),
            SetSuperElem => (4, 1),
            GetSuperPropKeep(_) => (2, 3),
            GetSuperElemKeep => (3, 4),
            Call(argc, _) | CallEval(argc, _) => (argc as u32 + 2, 1),
            CallEvalSpread => (3, 1),
            CallSpread => (3, 1),
            New(argc) => (argc as u32 + 1, 1),
            NewSpread => (2, 1),
            SuperCall(argc) => (argc as u32, 1),
            SuperCallSpread => (1, 1),
            Return | Throw => (1, 0),
            ThrowConst(..) => (0, 0),
            Jump(_) => (0, 0),
            JumpIfFalse(_) | JumpIfTrue(_) | JumpIfNullish(_) | JumpIfUndefined(_) | JumpIfNotUndefined(_) => (1, 0),
            JumpIfNotNullishKeep(_) => (1, 0),
            JumpIfFalseKeep(_) | JumpIfTrueKeep(_) => (1, 1),
            JumpIfStrictEq(_) => (2, 0),
            Add | Sub | Mul | Div | Mod | Exp | BitAnd | BitOr | BitXor | Shl | Shr | UShr | Eq | NotEq | StrictEq | StrictNotEq | Lt | LtEq | Gt | GtEq | In | Instanceof => (2, 1),
            Neg | Plus | Not | BitNot | Typeof | Void | Inc | Dec | ToNumeric | ToString | ToPropertyKey | PrivateIn(..) => (1, 1),
            WithHas(_) | WithGet(_) | ToObject => (1, 1),
            WithSet(_) => (2, 1),
            NewObject => (0, 1),
            NewArray(n) => (n, 1),
            ArrayPush | ArraySpread => (2, 1),
            ArrayHole => (1, 1),
            NewRegExp(..) | TemplateObject(_) | MakeClosure(_) | NewPrivateName(_) => (0, 1),
            MakeClass(_) => (1, 2),
            SetClassFields => (3, 2),
            InitFields => (0, 0),
            This | ThisChecked | NewTarget | Arguments | ArgsLength | Callee | ImportMeta => (0, 1),
            ArgsGet | DynamicImport(_) => (1, 1),
            DynamicImportWith(_) => (2, 1),
            GetIterator | GetIteratorReg | GetAsyncIterator => (1, 2),
            IteratorNextReg(..) => (0, 2),
            IteratorNextResult => (2, 1),
            IteratorNext => (2, 2),
            IteratorClose | IteratorCloseIfNotDone | IteratorCloseQuiet => (2, 0),
            ForInStart => (1, 1),
            ForInNext => (1, 2),
            IteratorStep | IteratorRest => (2, 3),
            Yield | AsyncYield | Await => (1, 1),
            GetPrivate => (2, 1),
            GetPrivateKeep => (2, 3),
            SetPrivate | DefinePrivate => (3, 1),
            CopyPrivate => (2, 1),
            TakePrivate => (1, 1),
            EvalSite(_) | DeclareEvalGlobalVar(_) => (0, 0),
            DeclareEvalGlobalFunction(_) => (1, 0),
            NewEvalVars | ResumeIsReturn | DeleteGlobal(_) => (0, 1),
            CheckCoercibleUnder => (2, 2),
            YieldStarStep(_) => (4, 3),
            YieldStarCheck => (3, 3),
            YStarIs(_) | ResumeMode => (0, 1),
            YieldRaw => (1, 1),
            IteratorStepReg(..) | IteratorRestReg(..) => (0, 1),
            IteratorCloseIfNotDoneReg(..) => (0, 0),
            IteratorCloseOnThrow(..) => (1, 1),
            DeclareEvalVar(_) => (1, 0),
            IteratorNextWith => (3, 3),
            StoreCompletion => (1, 0),
            LoadCompletion => (0, 1),
            Debugger | Nop => (0, 0),
            // Register forms never appear in the stack code that the
            // depth analysis runs on.
            _ => (0, 0),
        }
    }

    /// Stack effect on the taken edge of a conditional jump.
    pub fn taken_effect(&self) -> (u32, u32) {
        match *self {
            Op::JumpIfNotNullishKeep(_) => (1, 1),
            other => other.stack_effect(),
        }
    }

    /// No fall-through to the next instruction.
    pub fn is_terminator(&self) -> bool {
        matches!(self, Op::Jump(_) | Op::Return | Op::Throw | Op::ThrowConst(..))
    }
}

/// Operand stack depth before each instruction (above the registers), by
/// a forward data-flow pass over the control-flow graph; `None` marks
/// unreachable code. Fails when two paths reach an instruction with
/// different depths (a compiler bug).
pub fn compute_depths(ops: &[Op], handlers: &[Handler]) -> Result<Vec<Option<u32>>, String> {
    let n = ops.len();
    let mut depth: Vec<Option<u32>> = vec![None; n + 1];
    let mut work: Vec<usize> = Vec::new();
    let set = |depth: &mut Vec<Option<u32>>, work: &mut Vec<usize>, at: usize, d: u32| -> Result<(), String> {
        if at > n {
            return Err(format!("jump past end ({at})"));
        }
        match depth[at] {
            Some(x) if x == d => Ok(()),
            Some(x) => Err(format!("stack depth mismatch at {at}: {x} vs {d}")),
            None => {
                depth[at] = Some(d);
                work.push(at);
                Ok(())
            }
        }
    };
    if n > 0 {
        set(&mut depth, &mut work, 0, 0)?;
    }
    for h in handlers {
        set(&mut depth, &mut work, h.target as usize, h.stack_depth + 1)?;
    }
    while let Some(i) = work.pop() {
        if i >= n {
            continue;
        }
        let d = depth[i].unwrap();
        let op = ops[i];
        if let Some(t) = op.jump_target() {
            let (p, q) = op.taken_effect();
            if d < p {
                return Err(format!("stack underflow at {i} ({op:?})"));
            }
            set(&mut depth, &mut work, t as usize, d - p + q)?;
        }
        if !op.is_terminator() {
            let (p, q) = op.stack_effect();
            if d < p {
                return Err(format!("stack underflow at {i} ({op:?})"));
            }
            set(&mut depth, &mut work, i + 1, d - p + q)?;
        }
    }
    Ok(depth)
}
