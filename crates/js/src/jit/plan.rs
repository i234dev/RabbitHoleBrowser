//! What each instruction compiles to and the checks every backend relies
//! on, shared by the x86-64 and AArch64 template compilers.

use super::helpers::*;
use crate::bytecode::{FunctionCode, Op};

/// What an instruction compiles to.
pub(super) enum Class {
    /// A template of its own.
    Native,
    /// A call to `h_exec` (or a dedicated helper) and nothing else.
    Helper(usize, &'static str),
    /// Not compilable (the function stays interpreted).
    Reject(&'static str),
}

/// Stage 2 phase the compiler is at (docs/jit-design.md, section 7):
/// 2 straight-line numeric code and returns, 3 control flow and safe-point
/// ticks, 4 every non-call instruction (generic helper, property and
/// global caches), 5 calls and exceptions. Instructions of later phases
/// make a function not compilable.
pub(crate) const PHASE: u8 = 5;

pub(super) fn classify(op: &Op) -> Class {
    let c = classify_all(op);
    let phase = match op {
        Op::Jump(..) | Op::IncJumpIfLtRR(..) | Op::IncJumpIfLtRK(..) => 3,
        Op::JumpUnlessLtRR(..) | Op::JumpUnlessLtEqRR(..) | Op::JumpUnlessGtRR(..) | Op::JumpUnlessGtEqRR(..) => 3,
        Op::JumpUnlessLtRK(..) | Op::JumpUnlessLtEqRK(..) | Op::JumpUnlessGtRK(..) | Op::JumpUnlessGtEqRK(..) => 3,
        Op::JumpIfLtRR(..) | Op::JumpIfLtEqRR(..) | Op::JumpIfGtRR(..) | Op::JumpIfGtEqRR(..) => 3,
        Op::JumpIfLtRK(..) | Op::JumpIfLtEqRK(..) | Op::JumpIfGtRK(..) | Op::JumpIfGtEqRK(..) => 3,
        Op::JumpIfTrueR(..) | Op::JumpIfFalseR(..) => 3,
        Op::JumpIfStrictEqRR(..) | Op::JumpIfStrictNotEqRR(..) | Op::JumpIfStrictEqRK(..) | Op::JumpIfStrictNotEqRK(..) => 4,
        Op::JumpIfNullishR(..) | Op::JumpIfNotNullishR(..) | Op::JumpIfUndefinedR(..) | Op::JumpIfNotUndefinedR(..) => 4,
        Op::NotR(..) => 4,
        Op::GetGlobalR(..) | Op::SetGlobalR(..) => 4,
        Op::CallR(..) | Op::NewR(..) => 5,
        Op::ReturnR(..) => 2,
        _ => match c {
            Class::Native => 2,
            Class::Helper(..) => {
                if matches!(op, Op::Call(..) | Op::CallSpread | Op::New(..) | Op::NewSpread | Op::SuperCall(..) | Op::SuperCallSpread | Op::Return | Op::Throw | Op::ThrowConst(..)) {
                    5
                } else {
                    4
                }
            }
            Class::Reject(_) => 0,
        },
    };
    if phase > PHASE {
        return Class::Reject("instruction of a later phase");
    }
    c
}

fn classify_all(op: &Op) -> Class {
    use Class::*;
    let exec = Helper(h_exec as *const () as usize, "h_exec");
    match op {
        // Native templates.
        Op::Mov(..) | Op::MovRaw(..) | Op::LoadK(..) | Op::MovChecked(..) | Op::CheckInit(..) => Native,
        Op::AddRR(..) | Op::SubRR(..) | Op::MulRR(..) | Op::DivRR(..) | Op::ModRR(..) => Native,
        Op::AddRK(..) | Op::SubRK(..) | Op::MulRK(..) | Op::DivRK(..) | Op::ModRK(..) => Native,
        Op::BinRR(..) | Op::BinRK(..) | Op::CmpRR(..) | Op::CmpRK(..) => Native,
        Op::IncR(..) | Op::DecR(..) | Op::ToNumericR(..) | Op::UnR(..) | Op::NotR(..) => Native,
        Op::Jump(..) => Native,
        Op::JumpUnlessLtRR(..) | Op::JumpUnlessLtEqRR(..) | Op::JumpUnlessGtRR(..) | Op::JumpUnlessGtEqRR(..) => Native,
        Op::JumpUnlessLtRK(..) | Op::JumpUnlessLtEqRK(..) | Op::JumpUnlessGtRK(..) | Op::JumpUnlessGtEqRK(..) => Native,
        Op::JumpIfLtRR(..) | Op::JumpIfLtEqRR(..) | Op::JumpIfGtRR(..) | Op::JumpIfGtEqRR(..) => Native,
        Op::JumpIfLtRK(..) | Op::JumpIfLtEqRK(..) | Op::JumpIfGtRK(..) | Op::JumpIfGtEqRK(..) => Native,
        Op::JumpIfStrictEqRR(..) | Op::JumpIfStrictNotEqRR(..) | Op::JumpIfStrictEqRK(..) | Op::JumpIfStrictNotEqRK(..) => Native,
        Op::JumpIfTrueR(..) | Op::JumpIfFalseR(..) => Native,
        Op::JumpIfNullishR(..) | Op::JumpIfNotNullishR(..) | Op::JumpIfUndefinedR(..) | Op::JumpIfNotUndefinedR(..) => Native,
        Op::IncJumpIfLtRR(..) | Op::IncJumpIfLtRK(..) => Native,
        Op::Nop | Op::Debugger => Native,
        // Dedicated helpers.
        Op::ReturnR(..) => Native,
        Op::CallR(..) | Op::NewR(..) => Native,
        Op::GetGlobalR(..) | Op::SetGlobalR(..) => Native,
        Op::GetPropR(..) | Op::SetPropR(..) => Native,
        Op::GetElemR(..) | Op::SetElemR(..) => Native,
        Op::LoadThis(..) => Native,
        Op::GetLocalR(..) | Op::SetLocalR(..) | Op::GetLocalChecked(..) => Native,
        Op::DefinePropR(..) => Helper(h_define_prop as *const () as usize, "h_define_prop"),
        Op::StoreCompletionR(..) => Helper(h_store_completion as *const () as usize, "h_store_completion"),
        // Suspension points: the helper takes the frame off the stack and
        // leaves the run loop; a resumption enters at the frame's pc through
        // the entry table, like any other instruction boundary.
        Op::Yield | Op::Await | Op::AsyncYield | Op::YieldRaw | Op::IteratorNextWith => exec,
        Op::ResumeIsReturn | Op::ResumeMode | Op::YieldStarStep(..) | Op::YieldStarCheck | Op::YStarIs(..) => exec,
        Op::DeleteGlobal(..) | Op::CheckCoercibleUnder => exec,
        Op::CallEval(..) | Op::CallEvalSpread | Op::EvalSite(..) | Op::NewEvalVars | Op::DeclareEvalVar(..) | Op::DeclareEvalGlobalVar(..) | Op::DeclareEvalGlobalFunction(..) => Reject("direct eval"),
        // (These write a register of the frame out of line: no template
        // keeps one across an instruction it does not flow into.)
        Op::IteratorStepReg(..) | Op::IteratorNextReg(..) => Helper(h_iter_step as *const () as usize, "h_iter_step"),
        Op::IteratorRestReg(..) | Op::IteratorCloseIfNotDoneReg(..) | Op::IteratorCloseOnThrow(..) => exec,
        Op::GetPrivate | Op::GetPrivateKeep | Op::SetPrivate | Op::DefinePrivate | Op::CopyPrivate | Op::TakePrivate => exec,
        // Everything else: the interpreter's out-of-line code.
        Op::Const(..) | Op::Undefined | Op::Null | Op::True | Op::False | Op::Empty | Op::Pop | Op::Dup | Op::Dup2 | Op::Swap | Op::Rot3 | Op::Rot4 => exec,
        Op::GetReg(..) | Op::GetRegChecked(..) | Op::SetReg(..) | Op::SetRegChecked(..) => exec,
        Op::GetLocal(..) | Op::SetLocal(..) | Op::InitLocal(..) | Op::SetLocalChecked(..) | Op::GetImport(..) => exec,
        Op::GetGlobal(..) | Op::SetGlobal(..) | Op::TypeofGlobal(..) | Op::HasGlobal(..) | Op::GlobalDeclCheck | Op::DeclareGlobalVar(..) | Op::DeclareGlobalFunction(..) => exec,
        Op::DeclareGlobalLex(..) | Op::InitGlobalLex(..) | Op::PushScope(..) | Op::PopScope | Op::CopyScope => exec,
        Op::GetProp(..) | Op::SetProp(..) | Op::GetElem | Op::SetElem | Op::GetElemKeep | Op::GetPropKeep(..) | Op::GetMethod(..) => exec,
        Op::DeleteProp(..) | Op::DeleteElem | Op::DefineProp(..) | Op::DefineElem | Op::DefineMethod(..) | Op::DefineGetter(..) => exec,
        Op::DefineSetter(..) | Op::CopyDataProps | Op::CopyDataPropsExcluding | Op::SetProtoLiteral => exec,
        Op::GetSuperProp(..) | Op::SetSuperProp(..) | Op::GetSuperElem | Op::SetSuperElem => exec,
        Op::SuperBase | Op::SetHome(..) | Op::GetSuperPropKeep(..) | Op::GetSuperElemKeep => exec,
        Op::SuperCtor | Op::SuperCallWith(..) | Op::SuperCallWithSpread | Op::BindThis | Op::BindThisSlot(..) | Op::InitFieldsOf => exec,
        Op::Call(..) | Op::CallSpread | Op::New(..) | Op::NewSpread | Op::SuperCall(..) | Op::SuperCallSpread => exec,
        Op::Return | Op::Throw | Op::ThrowConst(..) => exec,
        Op::JumpIfFalse(..) | Op::JumpIfTrue(..) | Op::JumpIfNullish(..) | Op::JumpIfNotNullishKeep(..) | Op::JumpIfFalseKeep(..) => exec,
        Op::JumpIfTrueKeep(..) | Op::JumpIfUndefined(..) | Op::JumpIfNotUndefined(..) | Op::JumpIfStrictEq(..) => exec,
        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::Exp | Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::UShr => exec,
        Op::Eq | Op::NotEq | Op::StrictEq | Op::StrictNotEq | Op::Lt | Op::LtEq | Op::Gt | Op::GtEq | Op::In | Op::Instanceof => exec,
        Op::WithHas(..) | Op::WithGet(..) | Op::WithSet(..) | Op::ToObject | Op::Neg | Op::Plus | Op::Not | Op::BitNot | Op::Typeof | Op::Void | Op::Inc | Op::Dec => exec,
        Op::NewObject | Op::MakeClosure(..) => Helper(h_alloc_op as *const () as usize, "h_alloc_op"),
        Op::ToNumeric | Op::ToString | Op::ToPropertyKey | Op::PrivateIn(..) | Op::NewArray(..) | Op::ArrayPush => exec,
        Op::ArrayHole | Op::ArraySpread | Op::NewRegExp(..) | Op::TemplateObject(..) | Op::MakeClass(..) => exec,
        Op::SetClassFields | Op::NewPrivateName(..) | Op::InitFields | Op::This | Op::ThisChecked | Op::NewTarget | Op::Arguments => exec,
        Op::ArgsLength | Op::ArgsGet | Op::Callee | Op::ImportMeta | Op::DynamicImport(_) | Op::DynamicImportWith(_) | Op::GetIterator | Op::GetIteratorReg | Op::GetAsyncIterator => exec,
        Op::ForInNext => Helper(h_for_in_next as *const () as usize, "h_for_in_next"),
        Op::IteratorNextResult | Op::IteratorNext | Op::IteratorClose | Op::ForInStart | Op::IteratorStep => exec,
        Op::IteratorRest | Op::IteratorCloseIfNotDone | Op::IteratorCloseQuiet | Op::StoreCompletion | Op::LoadCompletion => exec,
    }
}

/// Validate operands the templates use directly (slots, constants, jump
/// targets); helpers index through the interpreter's checked paths.
pub(super) fn validate(code: &FunctionCode) -> Result<(), String> {
    let n = code.ops.len();
    let fs = code.frame_size();
    let nk = code.constants.len();
    if nk >= 1 << 27 {
        return Err("constant table too large".into());
    }
    let bad = |what: &str, pc: usize| Err(format!("invalid {what} at {pc}"));
    for (pc, op) in code.ops.iter().enumerate() {
        let (slots, k, t): (Vec<u16>, Option<u32>, Option<u32>) = match *op {
            Op::Mov(d, s) | Op::MovRaw(d, s) | Op::MovChecked(d, s) | Op::IncR(d, s) | Op::DecR(d, s) | Op::ToNumericR(d, s) | Op::NotR(d, s) | Op::UnR(_, d, s) => (vec![d, s], None, None),
            Op::CheckInit(r) | Op::ReturnR(r) | Op::LoadThis(r) => (vec![r], None, None),
            Op::GetPropR(a, b, _) | Op::SetPropR(a, b, _) | Op::DefinePropR(a, b, _) => (vec![a, b], None, None),
            Op::GetElemR(a, b, c) | Op::SetElemR(a, b, c) => (vec![a, b, c], None, None),
            Op::GetLocalR(r, _, _) | Op::SetLocalR(r, _, _) | Op::GetGlobalR(r, _) | Op::SetGlobalR(r, _) => (vec![r], None, None),
            Op::IteratorStepReg(a, b) | Op::IteratorNextReg(a, b) => (vec![a, b], None, None),
            Op::LoadK(d, c) => (vec![d], Some(c), None),
            Op::AddRR(d, a, b) | Op::SubRR(d, a, b) | Op::MulRR(d, a, b) | Op::DivRR(d, a, b) | Op::ModRR(d, a, b) | Op::BinRR(_, d, a, b) | Op::CmpRR(_, d, a, b) => (vec![d, a, b], None, None),
            Op::AddRK(d, a, c) | Op::SubRK(d, a, c) | Op::MulRK(d, a, c) | Op::DivRK(d, a, c) | Op::ModRK(d, a, c) | Op::BinRK(_, d, a, c) | Op::CmpRK(_, d, a, c) => (vec![d, a], Some(c as u32), None),
            Op::Jump(t) => (vec![], None, Some(t)),
            Op::JumpUnlessLtRR(a, b, t)
            | Op::JumpUnlessLtEqRR(a, b, t)
            | Op::JumpUnlessGtRR(a, b, t)
            | Op::JumpUnlessGtEqRR(a, b, t)
            | Op::JumpIfLtRR(a, b, t)
            | Op::JumpIfLtEqRR(a, b, t)
            | Op::JumpIfGtRR(a, b, t)
            | Op::JumpIfGtEqRR(a, b, t)
            | Op::JumpIfStrictEqRR(a, b, t)
            | Op::JumpIfStrictNotEqRR(a, b, t)
            | Op::IncJumpIfLtRR(a, b, t) => (vec![a, b], None, Some(t)),
            Op::JumpUnlessLtRK(a, c, t)
            | Op::JumpUnlessLtEqRK(a, c, t)
            | Op::JumpUnlessGtRK(a, c, t)
            | Op::JumpUnlessGtEqRK(a, c, t)
            | Op::JumpIfLtRK(a, c, t)
            | Op::JumpIfLtEqRK(a, c, t)
            | Op::JumpIfGtRK(a, c, t)
            | Op::JumpIfGtEqRK(a, c, t)
            | Op::JumpIfStrictEqRK(a, c, t)
            | Op::JumpIfStrictNotEqRK(a, c, t)
            | Op::IncJumpIfLtRK(a, c, t) => (vec![a], Some(c as u32), Some(t)),
            Op::JumpIfTrueR(s, t) | Op::JumpIfFalseR(s, t) | Op::JumpIfNullishR(s, t) | Op::JumpIfNotNullishR(s, t) | Op::JumpIfUndefinedR(s, t) | Op::JumpIfNotUndefinedR(s, t) => (vec![s], None, Some(t)),
            _ => (vec![], None, None),
        };
        if slots.iter().any(|&s| s as usize >= fs) {
            return bad("slot", pc);
        }
        if k.map(|k| k as usize >= nk).unwrap_or(false) {
            return bad("constant", pc);
        }
        if t.map(|t| t as usize >= n).unwrap_or(false) {
            return bad("jump target", pc);
        }
        if matches!(op, Op::IncJumpIfLtRR(..) | Op::IncJumpIfLtRK(..)) && pc + 2 >= n {
            return bad("loop latch", pc);
        }
    }
    // Execution never falls off the end (every path ends in a return,
    // throw or jump), but the last instruction must not fall through
    // into the out-of-line code either.
    match code.ops.last() {
        Some(Op::ReturnR(_) | Op::Return | Op::Throw | Op::ThrowConst(..) | Op::Jump(_)) => Ok(()),
        _ => Err("last instruction falls through".into()),
    }
}
