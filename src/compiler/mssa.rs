//! Mid-level CFG block-argument SSA (`mSSA`) IR and deterministic execution VM.
//!
//! Lowers `mCore` into CFG blocks with explicit block arguments, Perceus RC
//! annotations (`Dup`, `Drop`), `TailCall` terminators, and a deterministic
//! exact-arithmetic VM matching `eval.rs` semantics.

mod perceus;
mod typeclassopedia;

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::rc::Rc;

use crate::compiler::mcore::{
    CoreAltTag, CoreExpr, CoreFunc, CoreLit, CoreProgram, CtorMeta, CycleMode, OperandRepr, PrimOp,
    SHOW_DOUBLE, SHOW_FLOAT, SHOW_INTEGER, to_fixed_target,
};
use crate::containers::AvlSeqNode;
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::eval::{
    AssumeMode, EvalConfig, EvalResult, EvalStats, Value, bytes_from_public_value,
    widen_value_for_type,
};
use crate::fixed_int::{self, FixedError, FixedTy};
use crate::floating::{self, FloatArg, FloatError, FloatOp, FloatResult, Floating};
use crate::numeric::{
    BigInt, BigNat, BigRat, NumericError, NumericValue, StepLimit, Unmetered, WorkMeter,
};
use crate::packed::builtins::{dispatch_packed_builtin, vm_builtin};
use crate::packed::{ByteSlice, TextSlice};
use crate::ratio::{RatFunction, RatResult};
use crate::syntax::{BinOp, FloatWidth, TypeExpr};

mod bytes;
mod packed_values;

pub type BlockId = usize;
pub type VReg = usize;

/// Perceus RC and reuse telemetry for an [`SsaProgram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PerceusStats {
    pub dup_count: usize,
    pub drop_count: usize,
    pub drop_reuse_count: usize,
    pub reuse_allocs: usize,
    pub static_unique_reuses: usize,
    pub local_allocs: usize,
}

/// Complete `mSSA` program.
#[derive(Debug, Clone)]
pub struct SsaProgram {
    pub funcs: Vec<SsaFunc>,
    pub ctors: BTreeMap<String, CtorMeta>,
    pub perceus_stats: PerceusStats,
}

/// One function in `mSSA` block-argument SSA form.
#[derive(Debug, Clone)]
pub struct SsaFunc {
    pub name: String,
    pub is_pub: bool,
    pub params: Vec<VReg>,
    pub return_type: Option<TypeExpr>,
    pub blocks: Vec<SsaBlock>,
    pub num_vregs: usize,
}

/// A basic block with explicit block parameters (`phi`-free SSA).
#[derive(Debug, Clone)]
pub struct SsaBlock {
    pub id: BlockId,
    pub params: Vec<VReg>,
    pub insts: Vec<SsaInst>,
    pub term: SsaTerm,
}

/// Single SSA instruction.
#[derive(Debug, Clone)]
pub enum SsaInst {
    ConstLit {
        dst: VReg,
        lit: CoreLit,
    },
    Prim {
        dst: VReg,
        op: PrimOp,
        repr: OperandRepr,
        args: Vec<VReg>,
    },
    AllocCon {
        dst: VReg,
        type_name: String,
        type_module: Option<String>,
        tag: u32,
        ctor_name: String,
        field_names: Option<Vec<String>>,
        fields: Vec<VReg>,
    },
    AllocConReuse {
        dst: VReg,
        token: VReg,
        type_name: String,
        type_module: Option<String>,
        tag: u32,
        ctor_name: String,
        field_names: Option<Vec<String>>,
        fields: Vec<VReg>,
        static_unique: bool,
    },
    AllocTuple {
        dst: VReg,
        items: Vec<VReg>,
    },
    AllocList {
        dst: VReg,
        items: Vec<VReg>,
    },
    FieldGet {
        dst: VReg,
        src: VReg,
        field: String,
    },
    /// A copy of the structural record `src` in which `label` is `value` (Emet ADR 0149).
    RecordSet {
        dst: VReg,
        src: VReg,
        label: String,
        value: VReg,
    },
    /// The structural record `src` without the fields `removed` (Emet ADR 0149).
    RecordRest {
        dst: VReg,
        src: VReg,
        removed: Vec<String>,
    },
    CheckAlt {
        dst: VReg,
        src: VReg,
        pat: CoreAltTag,
    },
    LoadField {
        dst: VReg,
        src: VReg,
        pat: CoreAltTag,
        index: usize,
    },
    Call {
        dst: VReg,
        func: String,
        args: Vec<VReg>,
    },
    CallClosure {
        dst: VReg,
        callee: VReg,
        args: Vec<VReg>,
    },
    AllocThunk {
        dst: VReg,
        cycle_mode: CycleMode,
    },
    InitThunk {
        slot: VReg,
        func: String,
        captures: Vec<VReg>,
    },
    Force {
        dst: VReg,
        src: VReg,
    },
    CheckAssume {
        cond: VReg,
    },
    Dup {
        src: VReg,
    },
    Drop {
        src: VReg,
    },
    DropReuse {
        dst: VReg,
        src: VReg,
        arity: usize,
        static_unique: bool,
    },
    AllocLocal {
        reg: VReg,
    },
    Copy {
        dst: VReg,
        src: VReg,
    },
}

/// Basic block terminator.
#[derive(Debug, Clone)]
pub enum SsaTerm {
    Br {
        target: BlockId,
        args: Vec<VReg>,
    },
    CondBr {
        cond: VReg,
        then_target: BlockId,
        then_args: Vec<VReg>,
        else_target: BlockId,
        else_args: Vec<VReg>,
    },
    TailCall {
        func: String,
        args: Vec<VReg>,
    },
    TailCallClosure {
        callee: VReg,
        args: Vec<VReg>,
    },
    Return {
        val: VReg,
    },
    TrapMatchFail,
    Unreachable,
}

struct SsaBuilder {
    blocks: Vec<SsaBlock>,
    cur_block: BlockId,
    next_vreg: usize,
    joins: BTreeMap<String, (BlockId, Vec<VReg>)>,
    extra_funcs: Vec<SsaFunc>,
    func_name: String,
    next_thunk_id: usize,
}

impl SsaBuilder {
    fn new(func_name: String, num_params: usize) -> (Self, Vec<VReg>) {
        let params: Vec<VReg> = (0..num_params).collect();
        let entry = SsaBlock {
            id: 0,
            params: Vec::new(),
            insts: Vec::new(),
            term: SsaTerm::Unreachable,
        };
        (
            Self {
                blocks: vec![entry],
                cur_block: 0,
                next_vreg: num_params,
                joins: BTreeMap::new(),
                extra_funcs: Vec::new(),
                func_name,
                next_thunk_id: 0,
            },
            params,
        )
    }

    fn fresh_vreg(&mut self) -> VReg {
        let r = self.next_vreg;
        self.next_vreg += 1;
        r
    }

    fn new_block(&mut self, param_count: usize) -> (BlockId, Vec<VReg>) {
        let id = self.blocks.len();
        let params: Vec<VReg> = (0..param_count).map(|_| self.fresh_vreg()).collect();
        self.blocks.push(SsaBlock {
            id,
            params: params.clone(),
            insts: Vec::new(),
            term: SsaTerm::Unreachable,
        });
        (id, params)
    }

    fn emit(&mut self, inst: SsaInst) {
        self.blocks[self.cur_block].insts.push(inst);
    }

    fn terminate(&mut self, term: SsaTerm) {
        self.blocks[self.cur_block].term = term;
    }

    fn is_terminated(&self) -> bool {
        !matches!(self.blocks[self.cur_block].term, SsaTerm::Unreachable)
    }
}

/// Lowers an [`CoreProgram`] (`mCore`) into [`SsaProgram`] (`mSSA`).
pub fn lower_mcore_to_mssa(core: &CoreProgram) -> Result<SsaProgram, DiagnosticBag> {
    let mut funcs = Vec::new();
    let mut perceus_stats = PerceusStats::default();
    for cf in &core.funcs {
        let mut lowered = lower_core_func(cf)?;
        for f in &mut lowered {
            perceus::run_perceus_passes(f, &core.ctors, &mut perceus_stats);
        }
        funcs.extend(lowered);
    }
    Ok(SsaProgram {
        funcs,
        ctors: core.ctors.clone(),
        perceus_stats,
    })
}

fn lower_core_func(cf: &CoreFunc) -> Result<Vec<SsaFunc>, DiagnosticBag> {
    let (mut b, param_regs) = SsaBuilder::new(cf.name.clone(), cf.params.len());
    let mut env: BTreeMap<String, VReg> = BTreeMap::new();
    for (name, reg) in cf.params.iter().zip(param_regs.iter()) {
        env.insert(name.clone(), *reg);
    }

    lower_tail(&mut b, &cf.body, &env)?;

    let mut out = Vec::with_capacity(1 + b.extra_funcs.len());
    let extra = std::mem::take(&mut b.extra_funcs);
    out.push(SsaFunc {
        name: cf.name.clone(),
        is_pub: cf.is_pub,
        params: param_regs,
        return_type: cf.return_type.clone(),
        blocks: b.blocks,
        num_vregs: b.next_vreg,
    });
    out.extend(extra);
    Ok(out)
}

fn lower_tail(
    b: &mut SsaBuilder,
    expr: &CoreExpr,
    env: &BTreeMap<String, VReg>,
) -> Result<(), DiagnosticBag> {
    match expr {
        CoreExpr::MatchFail => {
            b.terminate(SsaTerm::TrapMatchFail);
            Ok(())
        }
        CoreExpr::App {
            func,
            args,
            is_tail: true,
        } => {
            let mut arg_regs = Vec::with_capacity(args.len());
            for a in args {
                arg_regs.push(lower_val(b, a, env)?);
            }
            if !b.is_terminated() {
                b.terminate(SsaTerm::TailCall {
                    func: func.clone(),
                    args: arg_regs,
                });
            }
            Ok(())
        }
        CoreExpr::CallClosure {
            callee,
            args,
            is_tail: true,
        } => {
            let c_reg = lower_val(b, callee, env)?;
            let mut arg_regs = Vec::with_capacity(args.len());
            for a in args {
                arg_regs.push(lower_val(b, a, env)?);
            }
            if !b.is_terminated() {
                b.terminate(SsaTerm::TailCallClosure {
                    callee: c_reg,
                    args: arg_regs,
                });
            }
            Ok(())
        }
        CoreExpr::Let {
            name, value, body, ..
        } => {
            let v_reg = lower_val(b, value, env)?;
            if b.is_terminated() {
                return Ok(());
            }
            b.emit(SsaInst::Dup { src: v_reg });
            let mut sub_env = env.clone();
            sub_env.insert(name.clone(), v_reg);
            lower_tail(b, body, &sub_env)
        }
        CoreExpr::LetThunk {
            name,
            cycle_mode,
            value,
            body,
        } => {
            let slot = emit_thunk_binding(b, name, *cycle_mode, value, env)?;
            let mut sub_env = env.clone();
            sub_env.insert(name.clone(), slot);
            lower_tail(b, body, &sub_env)
        }
        CoreExpr::LetRec { bindings, body } => {
            let sub_env = emit_letrec_bindings(b, bindings, env)?;
            lower_tail(b, body, &sub_env)
        }
        CoreExpr::Join {
            name,
            params,
            body,
            cont,
        } => {
            let (join_bb, join_params) = b.new_block(params.len());
            let saved_block = b.cur_block;
            let prev_join = b.joins.insert(name.clone(), (join_bb, join_params.clone()));

            let mut join_env = env.clone();
            for (p, r) in params.iter().zip(join_params.iter()) {
                join_env.insert(p.clone(), *r);
            }
            b.cur_block = join_bb;
            lower_tail(b, body, &join_env)?;

            b.cur_block = saved_block;
            lower_tail(b, cont, env)?;
            if let Some(prev) = prev_join {
                b.joins.insert(name.clone(), prev);
            } else {
                b.joins.remove(name);
            }
            Ok(())
        }
        CoreExpr::Jump { name, args } => {
            let mut arg_regs = Vec::with_capacity(args.len());
            for a in args {
                arg_regs.push(lower_val(b, a, env)?);
            }
            if let Some((target, _)) = b.joins.get(name) {
                let target = *target;
                b.terminate(SsaTerm::Br {
                    target,
                    args: arg_regs,
                });
            }
            Ok(())
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c_reg = lower_val(b, cond, env)?;
            if b.is_terminated() {
                return Ok(());
            }
            let (then_bb, _) = b.new_block(0);
            let (else_bb, _) = b.new_block(0);
            b.terminate(SsaTerm::CondBr {
                cond: c_reg,
                then_target: then_bb,
                then_args: Vec::new(),
                else_target: else_bb,
                else_args: Vec::new(),
            });
            b.cur_block = then_bb;
            lower_tail(b, then_br, env)?;
            b.cur_block = else_bb;
            lower_tail(b, else_br, env)?;
            Ok(())
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            let scrut_reg = lower_val(b, scrutinee, env)?;
            if b.is_terminated() {
                return Ok(());
            }
            for alt in alts {
                let cond_reg = b.fresh_vreg();
                b.emit(SsaInst::CheckAlt {
                    dst: cond_reg,
                    src: scrut_reg,
                    pat: alt.pat.clone(),
                });
                let (then_bb, _) = b.new_block(0);
                let (else_bb, _) = b.new_block(0);
                b.terminate(SsaTerm::CondBr {
                    cond: cond_reg,
                    then_target: then_bb,
                    then_args: Vec::new(),
                    else_target: else_bb,
                    else_args: Vec::new(),
                });
                b.cur_block = then_bb;
                let mut alt_env = env.clone();
                for (idx, bname) in alt.bindings.iter().enumerate() {
                    let fld = b.fresh_vreg();
                    b.emit(SsaInst::LoadField {
                        dst: fld,
                        src: scrut_reg,
                        pat: alt.pat.clone(),
                        index: idx,
                    });
                    alt_env.insert(bname.clone(), fld);
                }
                lower_tail(b, &alt.body, &alt_env)?;
                b.cur_block = else_bb;
            }
            if let Some(def) = default {
                lower_tail(b, def, env)?;
            } else {
                b.terminate(SsaTerm::TrapMatchFail);
            }
            Ok(())
        }
        CoreExpr::Assume { cond, body } => {
            let c_reg = lower_val(b, cond, env)?;
            if b.is_terminated() {
                return Ok(());
            }
            b.emit(SsaInst::CheckAssume { cond: c_reg });
            lower_tail(b, body, env)
        }
        other => {
            let v_reg = lower_val(b, other, env)?;
            if !b.is_terminated() {
                b.terminate(SsaTerm::Return { val: v_reg });
            }
            Ok(())
        }
    }
}

fn lower_val(
    b: &mut SsaBuilder,
    expr: &CoreExpr,
    env: &BTreeMap<String, VReg>,
) -> Result<VReg, DiagnosticBag> {
    match expr {
        CoreExpr::Var(name) => {
            if let Some(&reg) = env.get(name) {
                Ok(reg)
            } else {
                // Reference to a zero-arg global function or function value.
                let dst = b.fresh_vreg();
                b.emit(SsaInst::ConstLit {
                    dst,
                    lit: CoreLit::Symbol(format!("__fn:{name}")),
                });
                Ok(dst)
            }
        }
        CoreExpr::Lit(lit) => {
            let dst = b.fresh_vreg();
            b.emit(SsaInst::ConstLit {
                dst,
                lit: lit.clone(),
            });
            Ok(dst)
        }
        CoreExpr::Erased => {
            let dst = b.fresh_vreg();
            b.emit(SsaInst::ConstLit {
                dst,
                lit: CoreLit::Unit,
            });
            Ok(dst)
        }
        CoreExpr::MatchFail => {
            let dst = b.fresh_vreg();
            b.terminate(SsaTerm::TrapMatchFail);
            Ok(dst)
        }
        CoreExpr::Force(inner) => {
            let src = lower_val(b, inner, env)?;
            let dst = b.fresh_vreg();
            b.emit(SsaInst::Force { dst, src });
            Ok(dst)
        }
        CoreExpr::Let {
            name, value, body, ..
        } => {
            let v_reg = lower_val(b, value, env)?;
            if b.is_terminated() {
                return Ok(v_reg);
            }
            b.emit(SsaInst::Dup { src: v_reg });
            let mut sub_env = env.clone();
            sub_env.insert(name.clone(), v_reg);
            let res = lower_val(b, body, &sub_env)?;
            b.emit(SsaInst::Drop { src: v_reg });
            Ok(res)
        }
        CoreExpr::LetThunk {
            name,
            cycle_mode,
            value,
            body,
        } => {
            let slot = emit_thunk_binding(b, name, *cycle_mode, value, env)?;
            let mut sub_env = env.clone();
            sub_env.insert(name.clone(), slot);
            lower_val(b, body, &sub_env)
        }
        CoreExpr::LetRec { bindings, body } => {
            let sub_env = emit_letrec_bindings(b, bindings, env)?;
            lower_val(b, body, &sub_env)
        }
        CoreExpr::Join {
            name,
            params,
            body,
            cont,
        } => {
            let (join_bb, join_params) = b.new_block(params.len());
            let (merge_bb, merge_params) = b.new_block(1);
            let saved_block = b.cur_block;
            let prev_join = b.joins.insert(name.clone(), (join_bb, join_params.clone()));

            let mut join_env = env.clone();
            for (p, r) in params.iter().zip(join_params.iter()) {
                join_env.insert(p.clone(), *r);
            }
            b.cur_block = join_bb;
            let jval = lower_val(b, body, &join_env)?;
            if !b.is_terminated() {
                b.terminate(SsaTerm::Br {
                    target: merge_bb,
                    args: vec![jval],
                });
            }

            b.cur_block = saved_block;
            let cval = lower_val(b, cont, env)?;
            if !b.is_terminated() {
                b.terminate(SsaTerm::Br {
                    target: merge_bb,
                    args: vec![cval],
                });
            }

            if let Some(prev) = prev_join {
                b.joins.insert(name.clone(), prev);
            } else {
                b.joins.remove(name);
            }
            b.cur_block = merge_bb;
            Ok(merge_params[0])
        }
        CoreExpr::Jump { name, args } => {
            let mut arg_regs = Vec::with_capacity(args.len());
            for a in args {
                arg_regs.push(lower_val(b, a, env)?);
            }
            if let Some((target, _)) = b.joins.get(name) {
                let target = *target;
                b.terminate(SsaTerm::Br {
                    target,
                    args: arg_regs,
                });
            }
            Ok(b.fresh_vreg())
        }
        CoreExpr::Prim { op, repr, args } => {
            let mut arg_regs = Vec::with_capacity(args.len());
            for a in args {
                arg_regs.push(lower_val(b, a, env)?);
            }
            let dst = b.fresh_vreg();
            b.emit(SsaInst::Prim {
                dst,
                op: *op,
                repr: *repr,
                args: arg_regs,
            });
            Ok(dst)
        }
        CoreExpr::MakeCon {
            type_name,
            type_module,
            tag,
            ctor_name,
            field_names,
            fields,
        } => {
            let mut f_regs = Vec::with_capacity(fields.len());
            for f in fields {
                f_regs.push(lower_val(b, f, env)?);
            }
            let dst = b.fresh_vreg();
            b.emit(SsaInst::AllocCon {
                dst,
                type_name: type_name.clone(),
                type_module: type_module.clone(),
                tag: *tag,
                ctor_name: ctor_name.clone(),
                field_names: field_names.clone(),
                fields: f_regs,
            });
            Ok(dst)
        }
        CoreExpr::MakeTuple(items) => {
            let mut regs = Vec::with_capacity(items.len());
            for item in items {
                regs.push(lower_val(b, item, env)?);
            }
            let dst = b.fresh_vreg();
            b.emit(SsaInst::AllocTuple { dst, items: regs });
            Ok(dst)
        }
        CoreExpr::MakeList(items) => {
            let mut regs = Vec::with_capacity(items.len());
            for item in items {
                regs.push(lower_val(b, item, env)?);
            }
            let dst = b.fresh_vreg();
            b.emit(SsaInst::AllocList { dst, items: regs });
            Ok(dst)
        }
        // A structural record has the form that it has in the evaluator (Emet ADR 0149).
        CoreExpr::RecordMake { fields } => {
            let mut regs = Vec::with_capacity(fields.len());
            for (_, value) in fields {
                regs.push(lower_val(b, value, env)?);
            }
            let dst = b.fresh_vreg();
            b.emit(SsaInst::AllocCon {
                dst,
                type_name: "Record".to_owned(),
                type_module: None,
                tag: 0,
                ctor_name: "__Record".to_owned(),
                field_names: Some(fields.iter().map(|(label, _)| label.clone()).collect()),
                fields: regs,
            });
            Ok(dst)
        }
        CoreExpr::RecordSet {
            record,
            label,
            value,
        } => {
            let src = lower_val(b, record, env)?;
            let value = lower_val(b, value, env)?;
            let dst = b.fresh_vreg();
            b.emit(SsaInst::RecordSet {
                dst,
                src,
                label: label.clone(),
                value,
            });
            Ok(dst)
        }
        CoreExpr::RecordRest { record, removed } => {
            let src = lower_val(b, record, env)?;
            let dst = b.fresh_vreg();
            b.emit(SsaInst::RecordRest {
                dst,
                src,
                removed: removed.clone(),
            });
            Ok(dst)
        }
        CoreExpr::FieldGet { target, field, .. }
        | CoreExpr::RecordGet {
            record: target,
            label: field,
        } => {
            let src = lower_val(b, target, env)?;
            let dst = b.fresh_vreg();
            b.emit(SsaInst::FieldGet {
                dst,
                src,
                field: field.clone(),
            });
            Ok(dst)
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c_reg = lower_val(b, cond, env)?;
            let (then_bb, _) = b.new_block(0);
            let (else_bb, _) = b.new_block(0);
            let (merge_bb, merge_params) = b.new_block(1);
            b.terminate(SsaTerm::CondBr {
                cond: c_reg,
                then_target: then_bb,
                then_args: Vec::new(),
                else_target: else_bb,
                else_args: Vec::new(),
            });
            b.cur_block = then_bb;
            let t_reg = lower_val(b, then_br, env)?;
            if !b.is_terminated() {
                b.terminate(SsaTerm::Br {
                    target: merge_bb,
                    args: vec![t_reg],
                });
            }
            b.cur_block = else_bb;
            let e_reg = lower_val(b, else_br, env)?;
            if !b.is_terminated() {
                b.terminate(SsaTerm::Br {
                    target: merge_bb,
                    args: vec![e_reg],
                });
            }
            b.cur_block = merge_bb;
            Ok(merge_params[0])
        }
        CoreExpr::Case {
            scrutinee,
            alts,
            default,
        } => {
            let scrut_reg = lower_val(b, scrutinee, env)?;
            let (merge_bb, merge_params) = b.new_block(1);
            for alt in alts {
                let cond_reg = b.fresh_vreg();
                b.emit(SsaInst::CheckAlt {
                    dst: cond_reg,
                    src: scrut_reg,
                    pat: alt.pat.clone(),
                });
                let (then_bb, _) = b.new_block(0);
                let (else_bb, _) = b.new_block(0);
                b.terminate(SsaTerm::CondBr {
                    cond: cond_reg,
                    then_target: then_bb,
                    then_args: Vec::new(),
                    else_target: else_bb,
                    else_args: Vec::new(),
                });
                b.cur_block = then_bb;
                let mut alt_env = env.clone();
                for (idx, bname) in alt.bindings.iter().enumerate() {
                    let fld = b.fresh_vreg();
                    b.emit(SsaInst::LoadField {
                        dst: fld,
                        src: scrut_reg,
                        pat: alt.pat.clone(),
                        index: idx,
                    });
                    alt_env.insert(bname.clone(), fld);
                }
                let res = lower_val(b, &alt.body, &alt_env)?;
                if !b.is_terminated() {
                    b.terminate(SsaTerm::Br {
                        target: merge_bb,
                        args: vec![res],
                    });
                }
                b.cur_block = else_bb;
            }
            if let Some(def) = default {
                let d_res = lower_val(b, def, env)?;
                if !b.is_terminated() {
                    b.terminate(SsaTerm::Br {
                        target: merge_bb,
                        args: vec![d_res],
                    });
                }
            } else {
                b.terminate(SsaTerm::TrapMatchFail);
            }
            b.cur_block = merge_bb;
            Ok(merge_params[0])
        }
        CoreExpr::App { func, args, .. } => {
            let mut arg_regs = Vec::with_capacity(args.len());
            for a in args {
                arg_regs.push(lower_val(b, a, env)?);
            }
            let dst = b.fresh_vreg();
            b.emit(SsaInst::Call {
                dst,
                func: func.clone(),
                args: arg_regs,
            });
            Ok(dst)
        }
        CoreExpr::Closure { func, captures } => {
            if captures.is_empty() {
                let dst = b.fresh_vreg();
                b.emit(SsaInst::ConstLit {
                    dst,
                    lit: CoreLit::Symbol(format!("__fn:{func}")),
                });
                Ok(dst)
            } else {
                let fn_reg = b.fresh_vreg();
                b.emit(SsaInst::ConstLit {
                    dst: fn_reg,
                    lit: CoreLit::Symbol(format!("__fn:{func}")),
                });
                let mut fields = Vec::with_capacity(1 + captures.len());
                fields.push(fn_reg);
                for c in captures {
                    fields.push(lower_val(b, c, env)?);
                }
                let dst = b.fresh_vreg();
                b.emit(SsaInst::AllocCon {
                    dst,
                    type_name: "__Closure".to_owned(),
                    type_module: None,
                    tag: 0,
                    ctor_name: "__Closure".to_owned(),
                    field_names: None,
                    fields,
                });
                Ok(dst)
            }
        }
        CoreExpr::CallClosure { callee, args, .. } => {
            let c_reg = lower_val(b, callee, env)?;
            let mut arg_regs = Vec::with_capacity(args.len());
            for a in args {
                arg_regs.push(lower_val(b, a, env)?);
            }
            let dst = b.fresh_vreg();
            b.emit(SsaInst::CallClosure {
                dst,
                callee: c_reg,
                args: arg_regs,
            });
            Ok(dst)
        }
        CoreExpr::Perform { op, .. } => Err(DiagnosticBag::new().with(Diagnostic::error(
            DiagnosticCode::from_static("E04001"),
            Span::new("<mssa>", 1, 1, ByteRange::new(0, 0)),
            format!(
                "unhandled effect operation `{op}` is not supported by the built-in Wasm backend; use `--emit mcore-ir` or `--mimoid`"
            ),
        ))),
        CoreExpr::Handle { .. } | CoreExpr::Resume(_) => {
            Err(DiagnosticBag::new().with(Diagnostic::error(
                DiagnosticCode::from_static("E04001"),
                Span::new("<mssa>", 1, 1, ByteRange::new(0, 0)),
                "algebraic effect handlers are not supported by the built-in Wasm backend; use `--emit mcore-ir` or `--mimoid`",
            )))
        }
        CoreExpr::Assume { cond, body } => {
            let c_reg = lower_val(b, cond, env)?;
            b.emit(SsaInst::CheckAssume { cond: c_reg });
            lower_val(b, body, env)
        }
    }
}

fn emit_thunk_binding(
    b: &mut SsaBuilder,
    name: &str,
    cycle_mode: CycleMode,
    value: &CoreExpr,
    env: &BTreeMap<String, VReg>,
) -> Result<VReg, DiagnosticBag> {
    let slot = b.fresh_vreg();
    b.emit(SsaInst::AllocThunk {
        dst: slot,
        cycle_mode,
    });

    let mut thunk_env = env.clone();
    thunk_env.insert(name.to_owned(), slot);
    emit_thunk_init(b, name, slot, value, &thunk_env)?;
    Ok(slot)
}

/// Lowers the thunks of a `LetRec`: every slot is allocated first, so that
/// each thunk can capture all of them (Emet ADR 0134).
fn emit_letrec_bindings(
    b: &mut SsaBuilder,
    bindings: &[crate::compiler::mcore::CoreRecBinding],
    env: &BTreeMap<String, VReg>,
) -> Result<BTreeMap<String, VReg>, DiagnosticBag> {
    let mut rec_env = env.clone();
    let mut slots = Vec::with_capacity(bindings.len());
    for binding in bindings {
        let slot = b.fresh_vreg();
        b.emit(SsaInst::AllocThunk {
            dst: slot,
            cycle_mode: binding.cycle_mode,
        });
        rec_env.insert(binding.name.clone(), slot);
        slots.push(slot);
    }
    for (binding, slot) in bindings.iter().zip(slots) {
        emit_thunk_init(b, &binding.name, slot, &binding.value, &rec_env)?;
    }
    Ok(rec_env)
}

fn emit_thunk_init(
    b: &mut SsaBuilder,
    name: &str,
    slot: VReg,
    value: &CoreExpr,
    thunk_env: &BTreeMap<String, VReg>,
) -> Result<(), DiagnosticBag> {
    let capture_names: Vec<String> = thunk_env.keys().cloned().collect();
    let capture_regs: Vec<VReg> = capture_names.iter().map(|k| thunk_env[k]).collect();

    let thunk_fn_name = format!("{}__thunk_{}_{}", b.func_name, name, b.next_thunk_id);
    b.next_thunk_id += 1;

    let (mut tb, tparams) = SsaBuilder::new(thunk_fn_name.clone(), capture_names.len());
    let mut inner_env = BTreeMap::new();
    for (cname, treg) in capture_names.iter().zip(tparams.iter()) {
        inner_env.insert(cname.clone(), *treg);
    }
    lower_tail(&mut tb, value, &inner_env)?;
    let extra = std::mem::take(&mut tb.extra_funcs);
    b.extra_funcs.push(SsaFunc {
        name: thunk_fn_name.clone(),
        is_pub: false,
        params: tparams,
        return_type: None,
        blocks: tb.blocks,
        num_vregs: tb.next_vreg,
    });
    b.extra_funcs.extend(extra);

    b.emit(SsaInst::InitThunk {
        slot,
        func: thunk_fn_name,
        captures: capture_regs,
    });
    Ok(())
}

/// Renders a textual dump of an [`SsaProgram`] for `--dump-mssa`.
#[must_use]
pub fn dump_mssa(program: &SsaProgram) -> String {
    let mut out = String::from("; mSSA IR\n");
    for func in &program.funcs {
        let params: Vec<String> = func.params.iter().map(|r| format!("v{r}")).collect();
        let _ = writeln!(out, "fn {}({}) {{", func.name, params.join(", "));
        for bb in &func.blocks {
            let bparams: Vec<String> = bb.params.iter().map(|r| format!("v{r}")).collect();
            let _ = writeln!(out, "  bb{}({}):", bb.id, bparams.join(", "));
            for inst in &bb.insts {
                let _ = writeln!(out, "    {inst:?}");
            }
            let _ = writeln!(out, "    {:?}", bb.term);
        }
        let _ = writeln!(out, "}}");
    }
    out
}

// ============================================================================
// Deterministic mSSA Bytecode/Register VM (CI-native differential oracle)
// ============================================================================

#[derive(Debug)]
struct LiveCellGuard(Rc<Cell<usize>>);

impl Drop for LiveCellGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

#[derive(Debug, Clone, Default)]
struct VmRc(Option<(Rc<Cell<usize>>, Rc<LiveCellGuard>)>);

impl VmRc {
    fn none() -> Self {
        Self(None)
    }

    fn new_one(counter: &Rc<Cell<usize>>) -> Self {
        counter.set(counter.get() + 1);
        Self(Some((
            Rc::new(Cell::new(1)),
            Rc::new(LiveCellGuard(Rc::clone(counter))),
        )))
    }

    fn get(&self) -> usize {
        self.0.as_ref().map_or(0, |(c, _)| c.get())
    }

    fn inc(&self) {
        if let Some((c, _)) = &self.0 {
            c.set(c.get() + 1);
        }
    }

    fn dec_is_zero(&self) -> bool {
        if let Some((c, _)) = &self.0 {
            let cur = c.get();
            if cur <= 1 {
                c.set(0);
                return cur == 1;
            }
            c.set(cur - 1);
        }
        false
    }
}

/// The values inside a tuple, a list or a constructor. A copy of the value shares them, so a
/// value that holds the one before it twice at each level takes memory in proportion to its
/// depth (Emet ADR 0154).
#[derive(Debug, Clone)]
struct VmFields(Rc<Vec<VmVal>>);

impl VmFields {
    fn as_slice(&self) -> &[VmVal] {
        &self.0
    }

    /// The values. Copies them if another value shares them.
    fn into_vec(self) -> Vec<VmVal> {
        Rc::unwrap_or_clone(self.0)
    }
}

impl std::ops::Deref for VmFields {
    type Target = [VmVal];

    fn deref(&self) -> &[VmVal] {
        &self.0
    }
}

impl From<Vec<VmVal>> for VmFields {
    fn from(values: Vec<VmVal>) -> Self {
        Self(Rc::new(values))
    }
}

impl FromIterator<VmVal> for VmFields {
    fn from_iter<I: IntoIterator<Item = VmVal>>(values: I) -> Self {
        values.into_iter().collect::<Vec<_>>().into()
    }
}

impl IntoIterator for VmFields {
    type Item = VmVal;
    type IntoIter = std::vec::IntoIter<VmVal>;

    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}

#[derive(Debug, Clone)]
enum VmVal {
    Unit,
    Bool(bool),
    Nat(BigNat),
    Int(BigInt),
    Rat(BigRat),
    Floating(Floating),
    Char(char),
    String(String),
    Symbol(String),
    HostOpaque {
        type_tag: String,
        handle: u64,
    },
    Tuple(VmFields),
    List(VmFields),
    Bytes(ByteSlice),
    ByteString(ByteSlice),
    Text(TextSlice),
    Data {
        type_name: String,
        type_module: Option<String>,
        tag: u32,
        ctor_name: String,
        field_names: Option<Vec<String>>,
        fields: VmFields,
        rc: VmRc,
    },
    ReuseToken(Option<(Rc<Cell<usize>>, Rc<LiveCellGuard>)>),
    Thunk(Rc<RefCell<VmThunkState>>),
    Feedback(Rc<RefCell<VmThunkState>>),
    /// A `Seq` (Emet ADR 0157).
    Seq(Rc<AvlSeqNode<VmVal>>),
    /// An explicit `lazy` thunk (or a cyclic `where` binding), kept where it
    /// is put until a value is demanded (Emet ADR 0134).
    Lazy(Rc<RefCell<VmThunkState>>),
    /// A list cell whose rest is not a `Vec`, because the rest is a `Lazy`
    /// thunk or another such cell (Emet ADR 0134).
    LazyCons(Rc<(VmVal, VmVal)>),
}

#[derive(Debug, Clone)]
enum VmThunkState {
    Uninit,
    Pending { func: String, captures: Vec<VmVal> },
    Busy,
    Done(VmVal),
}

#[derive(Clone, Copy)]
enum VmIntrinsic {
    Mfix,
    MfixReader,
    ArrowLoop,
    PureFeedback,
    KleisliFeedback,
    ReaderFeedback,
    ArrowChoice {
        left: bool,
    },
    ChoiceApply {
        left: bool,
        kleisli: bool,
    },
    MapReaderChoice {
        left: bool,
    },
    ReaderPure,
    ArrowPair {
        second: bool,
    },
    PairApply {
        second: bool,
        kleisli: bool,
    },
    PairReader {
        second: bool,
    },
    ArrowSplit {
        fanout: bool,
    },
    ArrowSplitChoice,
    SplitChoiceApply {
        kleisli: bool,
    },
    ArrowFanin,
    FaninApply,
    ArrKleisli(&'static str),
    CategoryId {
        op: bool,
    },
    IdentityApply,
    CategoryKleisliId(&'static str),
    CategoryKleisliIdApply,
    ComposeKleisli,
    ComposeReader,
    ArrApply,
    ShowValue,
    Optional,
    AlternativeFold {
        list: bool,
    },
    ReadInt,
    ReadNat,
    /// A function of `std::Int` or `std::Word` with a fixed width.
    FixedWidth(&'static str, usize),
    /// A function of `std::Float` or `std::Double`, or a method at one of these types (Emet
    /// ADR 0146).
    Floating(FloatWidth, FloatOp),
    /// `recip` for `Rat`.
    RatRecip,
    /// `fromRational` and `realToFrac` for `Rat`.
    ToRat,
    /// A function of `std::Ratio`, `Int.toRat`, or `String.fromRat` (Emet ADR 0157).
    Rat(RatFunction),
    /// The conversion of an `Int` or a `Nat` to a fixed-width integer.
    ToFixed(FixedTy),
    StringLength,
    SplitApply {
        kleisli: bool,
        fanout: bool,
    },
    SplitReader,
}

impl VmIntrinsic {
    fn arity(self) -> usize {
        match self {
            Self::CategoryKleisliId(_) | Self::CategoryId { .. } => 0,
            Self::IdentityApply
            | Self::Mfix
            | Self::ArrowLoop
            | Self::ArrowChoice { .. }
            | Self::ArrowPair { .. }
            | Self::ArrKleisli(_)
            | Self::ShowValue
            | Self::Optional
            | Self::AlternativeFold { .. }
            | Self::ReadInt
            | Self::ReadNat
            | Self::StringLength => 1,
            Self::MfixReader
            | Self::PureFeedback
            | Self::KleisliFeedback
            | Self::ChoiceApply { kleisli: false, .. }
            | Self::MapReaderChoice { .. }
            | Self::ReaderPure
            | Self::ArrowSplit { .. }
            | Self::ArrowSplitChoice
            | Self::PairApply { .. }
            | Self::CategoryKleisliIdApply
            | Self::ArrowFanin => 2,
            Self::ReaderFeedback
            | Self::ChoiceApply { kleisli: true, .. }
            | Self::SplitApply { .. }
            | Self::PairReader { .. }
            | Self::SplitChoiceApply { .. }
            | Self::ComposeKleisli
            | Self::ComposeReader
            | Self::FaninApply
            | Self::ArrApply => 3,
            Self::SplitReader => 4,
            Self::FixedWidth(_, arity) => arity,
            Self::ToFixed(_) | Self::RatRecip | Self::ToRat => 1,
            Self::Floating(_, op) => op.arity(),
            Self::Rat(function) => function.arity(),
        }
    }

    fn from_symbol(name: &str) -> Option<Self> {
        Some(match name {
            "MonadFix.mfix" => Self::Mfix,
            "__typeclass_mfix_reader" => Self::MfixReader,
            "ArrowLoop.loopA" => Self::ArrowLoop,
            "__typeclass_loop_pure" => Self::PureFeedback,
            "__typeclass_loop_kleisli" => Self::KleisliFeedback,
            "__typeclass_loop_reader" => Self::ReaderFeedback,
            "ArrowChoice.leftA" => Self::ArrowChoice { left: true },
            "ArrowChoice.rightA" => Self::ArrowChoice { left: false },
            "__typeclass_left_pure" => Self::ChoiceApply {
                left: true,
                kleisli: false,
            },
            "__typeclass_right_pure" => Self::ChoiceApply {
                left: false,
                kleisli: false,
            },
            "__typeclass_left_kleisli" => Self::ChoiceApply {
                left: true,
                kleisli: true,
            },
            "__typeclass_right_kleisli" => Self::ChoiceApply {
                left: false,
                kleisli: true,
            },
            "__typeclass_reader_left" => Self::MapReaderChoice { left: true },
            "__typeclass_reader_right" => Self::MapReaderChoice { left: false },
            "__typeclass_reader_pure" => Self::ReaderPure,
            "Arrow.firstA" => Self::ArrowPair { second: false },
            "Arrow.secondA" => Self::ArrowPair { second: true },
            "__typeclass_first_pure" => Self::PairApply {
                second: false,
                kleisli: false,
            },
            "__typeclass_second_pure" => Self::PairApply {
                second: true,
                kleisli: false,
            },
            "__typeclass_first_kleisli" => Self::PairApply {
                second: false,
                kleisli: true,
            },
            "__typeclass_second_kleisli" => Self::PairApply {
                second: true,
                kleisli: true,
            },
            "__typeclass_first_reader" => Self::PairReader { second: false },
            "__typeclass_second_reader" => Self::PairReader { second: true },
            "Arrow.splitA" => Self::ArrowSplit { fanout: false },
            "Arrow.fanout" => Self::ArrowSplit { fanout: true },
            "__typeclass_split_pure" => Self::SplitApply {
                kleisli: false,
                fanout: false,
            },
            "__typeclass_split_kleisli" => Self::SplitApply {
                kleisli: true,
                fanout: false,
            },
            "__typeclass_fanout_pure" => Self::SplitApply {
                kleisli: false,
                fanout: true,
            },
            "__typeclass_fanout_kleisli" => Self::SplitApply {
                kleisli: true,
                fanout: true,
            },
            "ArrowChoice.splitChoice" => Self::ArrowSplitChoice,
            "__typeclass_split_choice_pure" => Self::SplitChoiceApply { kleisli: false },
            "__typeclass_split_choice_kleisli" => Self::SplitChoiceApply { kleisli: true },
            "__typeclass_split_reader" => Self::SplitReader,
            "ArrowChoice.fanin" => Self::ArrowFanin,
            "__typeclass_fanin_apply" => Self::FaninApply,
            "__typeclass_arr_apply" => Self::ArrApply,
            "Category.cid" => Self::CategoryId { op: false },
            "__typeclass_cid_op" => Self::CategoryId { op: true },
            "__typeclass_category_identity" => Self::IdentityApply,
            "__typeclass_kleisli_cid_apply" => Self::CategoryKleisliIdApply,
            "__typeclass_compose_kleisli_apply" => Self::ComposeKleisli,
            "__typeclass_compose_reader_apply" => Self::ComposeReader,
            "__typeclass_show_value" | SHOW_INTEGER | SHOW_FLOAT | SHOW_DOUBLE => Self::ShowValue,
            "__typeclass_alternative_fold_maybe" => Self::AlternativeFold { list: false },
            "__typeclass_alternative_fold_list" => Self::AlternativeFold { list: true },
            "Alternative.optional" => Self::Optional,
            "Read.readInt" | "Int.__read" => Self::ReadInt,
            "Nat.__read" => Self::ReadNat,
            "String.length" => Self::StringLength,
            "Fractional.recip::Rat" => Self::RatRecip,
            "Fractional.fromRational::Rat" | "Fractional.realToFrac::Rat" => Self::ToRat,
            "Float.__read" => Self::Floating(FloatWidth::F32, FloatOp::Read),
            "Double.__read" => Self::Floating(FloatWidth::F64, FloatOp::Read),
            _ if let Some((width, op)) = floating::function(name) => Self::Floating(width, op),
            _ if let Some(function) = RatFunction::from_name(name) => Self::Rat(function),
            _ if let Some(monad) = crate::stdlib::category_cid_monad(name) => {
                Self::CategoryKleisliId(monad)
            }
            _ if let Some(ty) = to_fixed_target(name) => Self::ToFixed(ty),
            _ if fixed_int::function(name).is_some() => {
                let function = crate::stdlib::lookup_by_canonical(name)?;
                Self::FixedWidth(function.canonical, function.arity)
            }
            _ => Self::ArrKleisli(crate::stdlib::arrow_arr_monad(name)?),
        })
    }
}

pub(crate) fn is_vm_intrinsic(name: &str) -> bool {
    VmIntrinsic::from_symbol(name).is_some()
}

enum VmCallTarget<'a> {
    Function(&'a SsaFunc),
    BytesBuiltin(&'static str),
    PackedBuiltin(&'static str, usize),
    Intrinsic(VmIntrinsic),
}

/// The number of arguments that a call target takes.
fn call_target_arity(target: &VmCallTarget<'_>) -> usize {
    match target {
        VmCallTarget::Function(function) => function.params.len(),
        VmCallTarget::PackedBuiltin(_, arity) => *arity,
        VmCallTarget::Intrinsic(intrinsic) => intrinsic.arity(),
        VmCallTarget::BytesBuiltin(name) => {
            crate::stdlib::lookup_by_canonical(name)
                .expect("resolved Bytes builtin has a standard library signature")
                .arity
        }
    }
}

struct Vm<'a> {
    funcs: BTreeMap<String, &'a SsaFunc>,
    config: &'a EvalConfig,
    steps: u64,
    tail_calls: u64,
    max_depth: usize,
    live_heap_cells: Rc<Cell<usize>>,
    reuse_hits: usize,
    /// Memo cells of the top-level 0-arity bindings (Emet ADR 0134).
    cafs: BTreeMap<String, Rc<RefCell<VmThunkState>>>,
}

/// Executes a compiled [`SsaProgram`] function deterministically.
pub fn exec_ssa_program(
    program: &SsaProgram,
    fn_name: &str,
    args: Vec<Value>,
    config: &EvalConfig,
) -> Result<EvalResult, DiagnosticBag> {
    let mut vm = Vm::new(program, config);
    let Some(&entry) = vm.funcs.get(fn_name) else {
        return Err(DiagnosticBag::new().with(Diagnostic::error(
            DiagnosticCode::from_static("E02102"),
            Span::new("<vm>", 1, 1, ByteRange::new(0, 0)),
            format!("undefined function `{fn_name}`"),
        )));
    };
    let vm_args: Vec<VmVal> = args.into_iter().map(value_to_vm).collect();
    let raw = vm
        .call_func(entry, vm_args, 0)
        .map_err(|d| DiagnosticBag::new().with(*d))?;
    let forced = vm
        .deep_force(raw, 0)
        .map_err(|d| DiagnosticBag::new().with(*d))?;
    let live_counter = Rc::clone(&vm.live_heap_cells);
    let steps = vm.steps;
    let tail_calls = vm.tail_calls;
    let max_non_tail_depth = vm.max_depth;
    drop(vm);
    let val = vm_to_value(forced);
    let widened = widen_value_for_type(val, entry.return_type.as_ref(), &|ctor| {
        program.ctors.get(ctor).map(|meta| &meta.fields)
    });
    Ok(EvalResult {
        value: widened,
        stats: EvalStats {
            steps,
            tail_calls,
            max_non_tail_depth,
            trace: Vec::new(),
            profile: None,
            live_heap_cells: live_counter.get(),
        },
    })
}

impl<'a> Vm<'a> {
    fn new(program: &'a SsaProgram, config: &'a EvalConfig) -> Self {
        Self {
            funcs: program.funcs.iter().map(|f| (f.name.clone(), f)).collect(),
            config,
            steps: 0,
            tail_calls: 0,
            max_depth: 0,
            live_heap_cells: Rc::new(Cell::new(0)),
            reuse_hits: 0,
            cafs: BTreeMap::new(),
        }
    }

    fn resolve_call_target(&self, name: &str) -> Result<VmCallTarget<'a>, Box<Diagnostic>> {
        // A compiled body of these functions would copy a list for each element
        // (Emet ADR 0157).
        if let Some((name, arity)) = vm_builtin(name) {
            return Ok(VmCallTarget::PackedBuiltin(name, arity));
        }
        if let Some(&function) = self.funcs.get(name) {
            return Ok(VmCallTarget::Function(function));
        }
        if let Some((name, arity)) = packed_values::builtin_name(name) {
            return Ok(VmCallTarget::PackedBuiltin(name, arity));
        }
        if let Some(name) = bytes::builtin_name(name) {
            return Ok(VmCallTarget::BytesBuiltin(name));
        }
        VmIntrinsic::from_symbol(name)
            .map(VmCallTarget::Intrinsic)
            .ok_or_else(|| vm_err("E02102", format!("undefined function `{name}`")))
    }

    fn append_forced_args(
        &mut self,
        prefix: &mut Vec<VmVal>,
        regs: &[VmVal],
        args: &[VReg],
        depth: usize,
    ) -> Result<(), Box<Diagnostic>> {
        prefix.reserve(args.len());
        for reg in args {
            prefix.push(self.force_keeping_lazy(regs[*reg].clone(), depth)?);
        }
        Ok(())
    }

    fn structural_record(&self, names: Vec<String>, fields: Vec<VmVal>) -> VmVal {
        VmVal::Data {
            type_name: "Record".to_owned(),
            type_module: None,
            tag: 0,
            ctor_name: "__Record".to_owned(),
            field_names: Some(names),
            fields: fields.into(),
            rc: VmRc::new_one(&self.live_heap_cells),
        }
    }

    /// Forces a value put in a strict place (an argument, a field, an
    /// element), but keeps an explicit `lazy` thunk as it is (Emet ADR 0134).
    fn force_keeping_lazy(&mut self, val: VmVal, depth: usize) -> Result<VmVal, Box<Diagnostic>> {
        match val {
            VmVal::Lazy(cell) => match &*cell.borrow() {
                VmThunkState::Done(done) => Ok(done.clone()),
                _ => Ok(VmVal::Lazy(Rc::clone(&cell))),
            },
            other => self.force(other, depth),
        }
    }

    /// Turns a list with a `lazy` rest into a `Vec` list, forcing every
    /// rest; each rest costs a step (Emet ADR 0134).
    fn force_list_spine(&mut self, val: VmVal, depth: usize) -> Result<VmVal, Box<Diagnostic>> {
        let VmVal::LazyCons(_) = val else {
            return Ok(val);
        };
        let mut out = Vec::new();
        let mut cur = val;
        loop {
            self.step()?;
            match self.force(cur, depth)? {
                VmVal::LazyCons(cell) => {
                    let (head, tail) = (*cell).clone();
                    out.push(head);
                    cur = tail;
                }
                VmVal::List(rest) => {
                    out.extend(rest);
                    return Ok(VmVal::List(out.into()));
                }
                _ => return Err(vm_err("E02101", "the rest of a list is not a list")),
            }
        }
    }

    /// Builtins and intrinsics read lists as `Vec`s, so a list with a `lazy`
    /// rest is forced before it is passed to them (Emet ADR 0134).
    fn lists_for_builtin(
        &mut self,
        target: &VmCallTarget<'a>,
        args: Vec<VmVal>,
        depth: usize,
    ) -> Result<Vec<VmVal>, Box<Diagnostic>> {
        if matches!(target, VmCallTarget::Function(_))
            || !args.iter().any(|a| matches!(a, VmVal::LazyCons(_)))
        {
            return Ok(args);
        }
        args.into_iter()
            .map(|a| self.force_list_spine(a, depth))
            .collect()
    }

    fn compare(
        &mut self,
        op: PrimOp,
        x: VmVal,
        y: VmVal,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        // Both operands are evaluated before the comparison.
        let x = self.force(x, depth)?;
        let y = self.force(y, depth)?;
        if let (VmVal::Floating(a), VmVal::Floating(b)) = (&x, &y)
            && op != PrimOp::Compare
            && a.is_unordered(*b)
        {
            return Ok(VmVal::Bool(op == PrimOp::Ne));
        }
        let mut meter = self.remaining_steps();
        let order = compare_vm_vals(x, y, &mut meter, &mut |val| self.force(val, depth));
        self.steps += meter.spent();
        let order = order?;
        Ok(VmVal::Bool(match op {
            PrimOp::Eq => order.is_eq(),
            PrimOp::Ne => order.is_ne(),
            PrimOp::Lt => order.is_lt(),
            PrimOp::Le => order.is_le(),
            PrimOp::Gt => order.is_gt(),
            PrimOp::Ge => order.is_ge(),
            _ => return Ok(VmVal::Int(BigInt::from_i64(order as i64))),
        }))
    }

    /// Builds `head : tail`. A tail that is an explicit `lazy` thunk or a
    /// list with such a tail makes a `LazyCons` cell (Emet ADR 0134).
    fn cons_keeping_lazy(
        &mut self,
        head: VmVal,
        tail: VmVal,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        let head = self.force_keeping_lazy(head, depth)?;
        let tail = self.force_keeping_lazy(tail, depth)?;
        match tail {
            VmVal::Lazy(_) | VmVal::LazyCons(_) => Ok(VmVal::LazyCons(Rc::new((head, tail)))),
            tail => eval_vm_prim(
                PrimOp::Cons,
                OperandRepr::Other,
                &[head, tail],
                &mut Unmetered,
            ),
        }
    }

    /// Calls a top-level 0-arity binding. A binding whose declared type is a
    /// plain value type is a CAF: it is evaluated once per run, and
    /// requesting it while it is evaluated is `E04102` (Emet ADR 0134).
    fn call_zero_arity(
        &mut self,
        function: &'a SsaFunc,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        if !function
            .return_type
            .as_ref()
            .is_some_and(TypeExpr::is_caf_value_type)
        {
            return self.call_func(function, Vec::new(), depth);
        }
        let cell = Rc::clone(
            self.cafs
                .entry(function.name.clone())
                .or_insert_with(|| Rc::new(RefCell::new(VmThunkState::Uninit))),
        );
        match &*cell.borrow() {
            VmThunkState::Done(val) => return Ok(val.clone()),
            VmThunkState::Busy => {
                return Err(vm_err(
                    "E04102",
                    format!(
                        "cyclic evaluation detected in top-level binding `{}`",
                        function.name
                    ),
                ));
            }
            VmThunkState::Uninit | VmThunkState::Pending { .. } => {}
        }
        *cell.borrow_mut() = VmThunkState::Busy;
        match self
            .call_func(function, Vec::new(), depth)
            .and_then(|val| self.force(val, depth))
        {
            Ok(val) => {
                *cell.borrow_mut() = VmThunkState::Done(val.clone());
                Ok(val)
            }
            Err(err) => {
                *cell.borrow_mut() = VmThunkState::Uninit;
                Err(err)
            }
        }
    }

    fn dispatch_call(
        &mut self,
        target: VmCallTarget<'a>,
        args: Vec<VmVal>,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        let args = self.lists_for_builtin(&target, args, depth)?;
        match target {
            VmCallTarget::Function(function) if args.is_empty() && function.params.is_empty() => {
                self.call_zero_arity(function, depth)
            }
            VmCallTarget::Function(function) => self.call_func(function, args, depth),
            VmCallTarget::BytesBuiltin(name) => bytes::eval_builtin(name, &args),
            VmCallTarget::PackedBuiltin(name, _) => self.call_packed_builtin(name, &args, depth),
            VmCallTarget::Intrinsic(intrinsic) => self.call_intrinsic(intrinsic, args, depth),
        }
    }

    fn call_packed_builtin(
        &mut self,
        name: &str,
        args: &[VmVal],
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        self.check_call_depth(depth)?;
        let mut meter = self.remaining_steps();
        let result = dispatch_packed_builtin(name, args, &mut meter, |callback, args| {
            self.call_packed_callback(callback.clone(), args, depth + 1)
        });
        self.steps += meter.spent();
        result.unwrap_or_else(|| Err(vm_err("E02102", format!("undefined function `{name}`"))))
    }

    fn call_packed_callback(
        &mut self,
        mut callee: VmVal,
        mut args: Vec<VmVal>,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        loop {
            self.step()?;
            let (name, mut supplied) = resolve_closure_target(self.force(callee, depth)?)?;
            let target = self.resolve_call_target(&name)?;
            let arity = call_target_arity(&target);
            let missing = arity.saturating_sub(supplied.len());
            let remaining = args.split_off(missing.min(args.len()));
            for arg in args {
                supplied.push(self.force(arg, depth)?);
            }
            if supplied.len() < arity {
                let fields = std::iter::once(VmVal::Symbol(format!("__fn:{name}")))
                    .chain(supplied)
                    .collect();
                return Ok(VmVal::Data {
                    type_name: "__Closure".to_owned(),
                    type_module: None,
                    tag: 0,
                    ctor_name: "__Closure".to_owned(),
                    field_names: None,
                    fields,
                    rc: VmRc::none(),
                });
            }
            callee = self.dispatch_call(target, supplied, depth)?;
            if remaining.is_empty() {
                return self.force(callee, depth);
            }
            args = remaining;
        }
    }

    fn check_call_depth(&mut self, depth: usize) -> Result<(), Box<Diagnostic>> {
        if depth > self.config.max_non_tail_depth {
            return Err(vm_err(
                "E04101",
                format!(
                    "non-tail call depth limit {} exceeded",
                    self.config.max_non_tail_depth
                ),
            ));
        }
        self.max_depth = self.max_depth.max(depth);
        Ok(())
    }

    /// The meter of a calculation on large numbers.
    fn remaining_steps(&self) -> StepLimit {
        StepLimit::new(self.config.step_limit.saturating_sub(self.steps))
    }

    /// Runs `calculate` and counts its steps.
    fn metered<T>(
        &mut self,
        calculate: impl FnOnce(&mut StepLimit) -> Result<T, NumericError>,
    ) -> Result<T, Box<Diagnostic>> {
        let mut meter = self.remaining_steps();
        let result = calculate(&mut meter);
        self.steps += meter.spent();
        result.map_err(map_num_err)
    }

    /// The number that `read` finds, in `Just`, or `Nothing` when the text is no number.
    fn read_number<T>(
        &mut self,
        read: impl FnOnce(&mut StepLimit) -> Result<T, NumericError>,
        value: fn(T) -> VmVal,
    ) -> Result<VmVal, Box<Diagnostic>> {
        let number = self.metered(|meter| match read(meter) {
            Err(NumericError::InvalidLiteral(_)) => Ok(None),
            number => number.map(Some),
        })?;
        Ok(bytes::maybe(number.map(value)))
    }

    fn step(&mut self) -> Result<(), Box<Diagnostic>> {
        self.steps += 1;
        if self.steps > self.config.step_limit {
            return Err(vm_err(
                "E04100",
                format!("evaluation step limit {} exceeded", self.config.step_limit),
            ));
        }
        Ok(())
    }

    fn force(&mut self, val: VmVal, depth: usize) -> Result<VmVal, Box<Diagnostic>> {
        let mut cur = val;
        while let VmVal::Thunk(cell) | VmVal::Feedback(cell) | VmVal::Lazy(cell) = cur {
            let action = {
                let mut state = cell.borrow_mut();
                match &*state {
                    VmThunkState::Done(v) => return Ok(v.clone()),
                    VmThunkState::Busy => {
                        return Err(vm_err(
                            "E04102",
                            "cyclic thunk evaluation detected in `where`/`lazy` binding",
                        ));
                    }
                    VmThunkState::Uninit => {
                        return Err(vm_err("E04102", "uninitialized thunk forced"));
                    }
                    VmThunkState::Pending { func, captures } => {
                        let f = func.clone();
                        let caps = captures.clone();
                        *state = VmThunkState::Busy;
                        (f, caps)
                    }
                }
            };
            let func = self.funcs.get(&action.0).copied().ok_or_else(|| {
                vm_err("E02102", format!("missing thunk function `{}`", action.0))
            })?;
            let computed = self.call_func(func, action.1, depth + 1)?;
            *cell.borrow_mut() = VmThunkState::Done(computed.clone());
            cur = computed;
        }
        Ok(cur)
    }

    fn deep_force(&mut self, val: VmVal, depth: usize) -> Result<VmVal, Box<Diagnostic>> {
        let forced = self.force(val, depth)?;
        match forced {
            VmVal::Tuple(xs) => {
                let mut out = Vec::with_capacity(xs.len());
                for x in xs {
                    out.push(self.deep_force(x, depth)?);
                }
                Ok(VmVal::Tuple(out.into()))
            }
            VmVal::List(xs) => {
                let mut out = Vec::with_capacity(xs.len());
                for x in xs {
                    out.push(self.deep_force(x, depth)?);
                }
                Ok(VmVal::List(out.into()))
            }
            VmVal::LazyCons(cell) => {
                // Deep forcing demands the `lazy` rest too (Emet ADR 0134).
                let list = self.force_list_spine(VmVal::LazyCons(cell), depth)?;
                self.deep_force(list, depth)
            }
            VmVal::Data {
                type_name,
                type_module,
                tag,
                ctor_name,
                field_names,
                fields,
                rc,
            } => {
                let mut out = Vec::with_capacity(fields.len());
                for f in fields {
                    if ctor_name == "__Closure" && matches!(f, VmVal::Feedback(_)) {
                        out.push(f);
                    } else {
                        out.push(self.deep_force(f, depth)?);
                    }
                }
                Ok(VmVal::Data {
                    type_name,
                    type_module,
                    tag,
                    ctor_name,
                    field_names,
                    fields: out.into(),
                    rc,
                })
            }
            other => Ok(other),
        }
    }

    // A fixed-point primitive supplies the one value that may be a busy cell.
    // Regular calls still force ordinary arguments before passing them here.
    fn apply_intrinsic_callback(
        &mut self,
        function: VmVal,
        new_args: Vec<VmVal>,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        let (name, mut args) = resolve_closure_target(self.force(function, depth)?)?;
        let target = self.resolve_call_target(&name)?;
        args.extend(new_args);
        if let VmCallTarget::Function(function) = target {
            let arity = function.params.len();
            if args.len() < arity {
                return Ok(vm_closure(&name, args));
            }
            if args.len() > arity {
                let excess = args.split_off(arity);
                let partial_result = self.call_func(function, args, depth + 1)?;
                return self.apply_intrinsic_callback(partial_result, excess, depth + 1);
            }
            self.call_func(function, args, depth + 1)
        } else {
            self.dispatch_call(target, args, depth + 1)
        }
    }

    fn call_intrinsic(
        &mut self,
        intrinsic: VmIntrinsic,
        args: Vec<VmVal>,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        self.step()?;
        match (intrinsic, args.as_slice()) {
            (VmIntrinsic::ShowValue, [value]) => {
                let value = vm_to_value(value.clone());
                self.metered(|meter| crate::eval::show_value_metered(&value, meter))
                    .map(VmVal::String)
            }
            (VmIntrinsic::ReadInt, [VmVal::String(value)]) => self.read_number(
                |meter| BigInt::from_decimal(value.trim(), meter),
                VmVal::Int,
            ),
            (VmIntrinsic::ReadNat, [VmVal::String(value)]) => self.read_number(
                |meter| BigNat::from_decimal(value.trim(), meter),
                VmVal::Nat,
            ),
            (VmIntrinsic::ToFixed(ty), [value]) => {
                let value = vm_int(value).ok_or_else(|| not_an_integer("conversion"))?;
                ty.in_range(value)
                    .map(|n| fixed_value(ty, n))
                    .map_err(fixed_err)
            }
            (VmIntrinsic::Floating(width, op), args) => {
                let args: Option<Vec<_>> = args
                    .iter()
                    .map(|arg| match arg {
                        VmVal::Floating(x) => Some(FloatArg::Floating(*x)),
                        VmVal::String(text) => Some(FloatArg::Text(text)),
                        arg => to_numeric(arg).map(FloatArg::Exact),
                    })
                    .collect();
                let result = match args {
                    Some(args) => {
                        let mut meter = self.remaining_steps();
                        let result = op.apply(width, &args, &mut meter);
                        self.steps += meter.spent();
                        result.map_err(|err| match err {
                            FloatError::Number(err) => map_num_err(err),
                            FloatError::Endless => vm_err("E04100", floating::ENDLESS),
                        })?
                    }
                    None => None,
                };
                match result {
                    Some(FloatResult::Floating(x)) => Ok(VmVal::Floating(x)),
                    Some(FloatResult::Bool(b)) => Ok(VmVal::Bool(b)),
                    Some(FloatResult::Read(x)) => Ok(bytes::maybe(x.map(VmVal::Floating))),
                    Some(FloatResult::Rat(r)) => Ok(VmVal::Rat(r)),
                    Some(FloatResult::Integer(n)) => Ok(VmVal::Int(n)),
                    Some(FloatResult::Split(n, x)) => {
                        Ok(VmVal::Tuple(vec![VmVal::Int(n), VmVal::Floating(x)].into()))
                    }
                    Some(FloatResult::List(xs)) => Ok(VmVal::List(
                        xs.into_iter()
                            .map(VmVal::Floating)
                            .collect::<Vec<_>>()
                            .into(),
                    )),
                    Some(FloatResult::Decoded(m, e)) => Ok(VmVal::Tuple(
                        vec![VmVal::Int(m), VmVal::Int(BigInt::from_i64(e))].into(),
                    )),
                    None => Err(vm_err(
                        "E02101",
                        format!("a function of `{width}` requires a number"),
                    )),
                }
            }
            (VmIntrinsic::RatRecip, [value]) => {
                let value = vm_rat(value)?;
                self.metered(|meter| BigRat::one().checked_div(&value, meter))
                    .map(VmVal::Rat)
            }
            (VmIntrinsic::ToRat, [VmVal::Floating(x)]) => {
                self.metered(|meter| x.to_rat(meter)).map(VmVal::Rat)
            }
            (VmIntrinsic::ToRat, [value]) => vm_rat(value).map(VmVal::Rat),
            (VmIntrinsic::Rat(function), args) => {
                let args = args.iter().map(vm_rat).collect::<Result<Vec<_>, _>>()?;
                let mut meter = self.remaining_steps();
                let result = function.apply(&args, &mut meter);
                self.steps += meter.spent();
                let result = result
                    .ok_or_else(|| vm_err("E02101", "wrong number of arguments"))?
                    .map_err(|err| vm_err(err.code(), err.to_string()))?;
                Ok(match result {
                    RatResult::Rat(x) => VmVal::Rat(x),
                    RatResult::Int(n) => VmVal::Int(n),
                    RatResult::Maybe(x) => bytes::maybe(x.map(VmVal::Rat)),
                    RatResult::Split(n, x) => {
                        VmVal::Tuple(vec![VmVal::Int(n), VmVal::Rat(x)].into())
                    }
                    RatResult::Text(text) => VmVal::String(text),
                })
            }
            (VmIntrinsic::FixedWidth(name, _), args) => {
                let args: Option<Vec<BigInt>> = args.iter().map(vm_int).collect();
                let result = args
                    .and_then(|args| fixed_int::call(name, &args))
                    .ok_or_else(|| not_an_integer(name))?;
                match result {
                    Ok(n) if fixed_int::returns_nat(name) => Ok(VmVal::Nat(n.abs())),
                    Ok(n) => Ok(VmVal::Int(n)),
                    Err(err) => Err(fixed_err(err)),
                }
            }
            (VmIntrinsic::StringLength, [VmVal::String(value)]) => {
                Ok(VmVal::Nat(BigNat::from_u64(value.chars().count() as u64)))
            }
            (VmIntrinsic::Mfix, [function]) => self.monad_fix(function, depth),
            (VmIntrinsic::MfixReader, [function, environment]) => {
                let (cell, feedback) = busy_feedback();
                let result = self.apply_intrinsic_callback(
                    function.clone(),
                    vec![feedback, environment.clone()],
                    depth,
                )?;
                *cell.borrow_mut() = VmThunkState::Done(result.clone());
                Ok(result)
            }
            (VmIntrinsic::ArrowLoop, [function]) => {
                if let VmVal::Data {
                    type_name, fields, ..
                } = function
                    && type_name == "Kleisli"
                    && let [callback] = fields.as_slice()
                {
                    Ok(vm_wrapper(
                        "Kleisli",
                        vm_closure("__typeclass_loop_kleisli", vec![callback.clone()]),
                    ))
                } else {
                    Ok(vm_closure("__typeclass_loop_pure", vec![function.clone()]))
                }
            }
            (VmIntrinsic::PureFeedback, [function, arg]) => {
                let (cell, feedback) = busy_feedback();
                let input = VmVal::Tuple(vec![arg.clone(), feedback].into());
                let result = self.apply_intrinsic_callback(function.clone(), vec![input], depth)?;
                tie_feedback_pair(&cell, result)
            }
            (VmIntrinsic::KleisliFeedback, [function, arg]) => {
                self.kleisli_loop(function, arg, depth)
            }
            (VmIntrinsic::ReaderFeedback, [function, arg, environment]) => {
                let (cell, feedback) = busy_feedback();
                let input = VmVal::Tuple(vec![arg.clone(), feedback].into());
                let pair = self.apply_intrinsic_callback(
                    function.clone(),
                    vec![input, environment.clone()],
                    depth,
                )?;
                tie_feedback_pair(&cell, pair)
            }
            _ => self.call_choice_intrinsic(intrinsic, args, depth),
        }
    }

    fn monad_fix(&mut self, function: &VmVal, depth: usize) -> Result<VmVal, Box<Diagnostic>> {
        let mut list = Vec::new();
        loop {
            let (cell, feedback) = busy_feedback();
            let result = self.apply_intrinsic_callback(function.clone(), vec![feedback], depth)?;
            match result {
                VmVal::List(values) => {
                    if let Some(current) = values.get(list.len()) {
                        *cell.borrow_mut() = VmThunkState::Done(current.clone());
                        list.push(current.clone());
                    } else {
                        return Ok(VmVal::List(list.into()));
                    }
                }
                VmVal::Data {
                    ref ctor_name,
                    ref fields,
                    ..
                } if matches!(ctor_name.as_str(), "Just" | "Right" | "Identity")
                    && fields.len() == 1 =>
                {
                    *cell.borrow_mut() = VmThunkState::Done(fields[0].clone());
                    return Ok(result);
                }
                VmVal::Data { ref ctor_name, .. }
                    if matches!(ctor_name.as_str(), "Nothing" | "Left") =>
                {
                    return Ok(result);
                }
                other if resolve_closure_target(other.clone()).is_ok() => {
                    return Ok(vm_closure(
                        "__typeclass_mfix_reader",
                        vec![function.clone()],
                    ));
                }
                _ => return Err(vm_err("E02114", "unsupported MonadFix result in mSSA")),
            }
        }
    }

    fn kleisli_loop(
        &mut self,
        function: &VmVal,
        arg: &VmVal,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        let mut list = Vec::new();
        loop {
            let (cell, feedback) = busy_feedback();
            let input = VmVal::Tuple(vec![arg.clone(), feedback].into());
            let result = self.apply_intrinsic_callback(function.clone(), vec![input], depth)?;
            match result {
                VmVal::List(values) => {
                    if let Some(pair) = values.get(list.len()) {
                        list.push(tie_feedback_pair(&cell, pair.clone())?);
                    } else {
                        return Ok(VmVal::List(list.into()));
                    }
                }
                VmVal::Data {
                    type_name,
                    type_module,
                    tag,
                    ctor_name,
                    field_names,
                    fields,
                    ..
                } if matches!(ctor_name.as_str(), "Just" | "Right" | "Identity")
                    && fields.len() == 1 =>
                {
                    let pair = fields[0].clone();
                    let item = tie_feedback_pair(&cell, pair)?;
                    return Ok(VmVal::Data {
                        type_name,
                        type_module,
                        tag,
                        ctor_name,
                        field_names,
                        fields: vec![item].into(),
                        rc: VmRc::none(),
                    });
                }
                other if resolve_closure_target(other.clone()).is_ok() => {
                    return Ok(vm_closure(
                        "__typeclass_loop_reader",
                        vec![function.clone(), arg.clone()],
                    ));
                }
                other => return Ok(other),
            }
        }
    }

    fn call_func(
        &mut self,
        mut func: &'a SsaFunc,
        mut args: Vec<VmVal>,
        depth: usize,
    ) -> Result<VmVal, Box<Diagnostic>> {
        self.check_call_depth(depth)?;

        'tail_loop: loop {
            self.step()?;
            let mut regs = vec![VmVal::Unit; func.num_vregs.max(func.params.len())];
            for (p_reg, arg_val) in func.params.iter().zip(args) {
                regs[*p_reg] = arg_val;
            }
            let mut bb_id: BlockId = 0;

            loop {
                let bb = &func.blocks[bb_id];
                for inst in &bb.insts {
                    self.step()?;
                    match inst {
                        SsaInst::ConstLit { dst, lit } => {
                            regs[*dst] = lit_to_vm(lit);
                        }
                        SsaInst::Prim {
                            dst,
                            op,
                            repr,
                            args: pargs,
                        } => {
                            if let (PrimOp::Cons, [h, t]) = (op, pargs.as_slice()) {
                                regs[*dst] = self.cons_keeping_lazy(
                                    regs[*h].clone(),
                                    regs[*t].clone(),
                                    depth,
                                )?;
                                continue;
                            }
                            if let (true, [x, y]) = (op.compares(), pargs.as_slice()) {
                                let (x, y) = (regs[*x].clone(), regs[*y].clone());
                                regs[*dst] = self.compare(*op, x, y, depth)?;
                                continue;
                            }
                            let mut vals = Vec::with_capacity(pargs.len());
                            for r in pargs {
                                let val = self.force(regs[*r].clone(), depth)?;
                                vals.push(self.force_list_spine(val, depth)?);
                            }
                            let mut meter = self.remaining_steps();
                            let result = eval_vm_prim(*op, *repr, &vals, &mut meter);
                            self.steps += meter.spent();
                            regs[*dst] = result?;
                        }
                        SsaInst::AllocCon {
                            dst,
                            type_name,
                            type_module,
                            tag,
                            ctor_name,
                            field_names,
                            fields,
                        } => {
                            let mut fvals = Vec::with_capacity(fields.len());
                            for r in fields {
                                let val = regs[*r].clone();
                                if ctor_name == "__Closure" && matches!(val, VmVal::Feedback(_)) {
                                    fvals.push(val);
                                } else {
                                    fvals.push(self.force_keeping_lazy(val, depth)?);
                                }
                            }
                            regs[*dst] = VmVal::Data {
                                type_name: type_name.clone(),
                                type_module: type_module.clone(),
                                tag: *tag,
                                ctor_name: ctor_name.clone(),
                                field_names: field_names.clone(),
                                fields: fvals.into(),
                                rc: VmRc::new_one(&self.live_heap_cells),
                            };
                        }
                        SsaInst::AllocConReuse {
                            dst,
                            token,
                            type_name,
                            type_module,
                            tag,
                            ctor_name,
                            field_names,
                            fields,
                            ..
                        } => {
                            let mut fvals = Vec::with_capacity(fields.len());
                            for r in fields {
                                let val = regs[*r].clone();
                                if ctor_name == "__Closure" && matches!(val, VmVal::Feedback(_)) {
                                    fvals.push(val);
                                } else {
                                    fvals.push(self.force_keeping_lazy(val, depth)?);
                                }
                            }
                            let reused_rc = match std::mem::replace(&mut regs[*token], VmVal::Unit)
                            {
                                VmVal::ReuseToken(Some((rc, guard))) => {
                                    rc.set(1);
                                    self.reuse_hits += 1;
                                    VmRc(Some((rc, guard)))
                                }
                                _ => VmRc::new_one(&self.live_heap_cells),
                            };
                            regs[*dst] = VmVal::Data {
                                type_name: type_name.clone(),
                                type_module: type_module.clone(),
                                tag: *tag,
                                ctor_name: ctor_name.clone(),
                                field_names: field_names.clone(),
                                fields: fvals.into(),
                                rc: reused_rc,
                            };
                        }
                        SsaInst::AllocTuple { dst, items } => {
                            let mut vals = Vec::with_capacity(items.len());
                            for r in items {
                                vals.push(self.force_keeping_lazy(regs[*r].clone(), depth)?);
                            }
                            regs[*dst] = VmVal::Tuple(vals.into());
                        }
                        SsaInst::AllocList { dst, items } => {
                            let mut vals = Vec::with_capacity(items.len());
                            for r in items {
                                vals.push(self.force_keeping_lazy(regs[*r].clone(), depth)?);
                            }
                            regs[*dst] = VmVal::List(vals.into());
                        }
                        SsaInst::FieldGet { dst, src, field } => {
                            let target = self.force(regs[*src].clone(), depth)?;
                            let VmVal::Data {
                                field_names: Some(names),
                                fields,
                                ..
                            } = target
                            else {
                                return Err(vm_err("E02108", "record field access on non-record"));
                            };
                            let idx = names.iter().position(|n| n == field).ok_or_else(|| {
                                vm_err("E02108", format!("unknown field `{field}`"))
                            })?;
                            regs[*dst] = fields[idx].clone();
                        }
                        SsaInst::RecordSet {
                            dst,
                            src,
                            label,
                            value,
                        } => {
                            let record = self.force(regs[*src].clone(), depth)?;
                            let value = self.force_keeping_lazy(regs[*value].clone(), depth)?;
                            let (mut names, mut fields) = record_fields(record)?;
                            match names.binary_search(label) {
                                Ok(idx) => fields[idx] = value,
                                Err(idx) => {
                                    names.insert(idx, label.clone());
                                    fields.insert(idx, value);
                                }
                            }
                            regs[*dst] = self.structural_record(names, fields);
                        }
                        SsaInst::RecordRest { dst, src, removed } => {
                            let record = self.force(regs[*src].clone(), depth)?;
                            let (names, fields) = record_fields(record)?;
                            let (names, fields) = names
                                .into_iter()
                                .zip(fields)
                                .filter(|(name, _)| !removed.contains(name))
                                .unzip();
                            regs[*dst] = self.structural_record(names, fields);
                        }
                        SsaInst::CheckAlt { dst, src, pat } => {
                            let v = self.force(regs[*src].clone(), depth)?;
                            let mut meter = self.remaining_steps();
                            let matched = match_alt_tag(&v, pat, &mut meter);
                            self.steps += meter.spent();
                            let matched = matched?;
                            regs[*dst] = VmVal::Bool(matched);
                        }
                        SsaInst::LoadField {
                            dst,
                            src,
                            pat,
                            index,
                        } => {
                            let v = self.force(regs[*src].clone(), depth)?;
                            let loaded = extract_alt_field(&v, pat, *index)?;
                            if let VmVal::Data { rc, .. } = &v
                                && rc.get() > 1
                                && let VmVal::Data { rc: child_rc, .. } = &loaded
                            {
                                child_rc.inc();
                            }
                            regs[*dst] = loaded;
                        }
                        SsaInst::Call {
                            dst,
                            func: target_name,
                            args: call_args,
                        } => {
                            let target = self.resolve_call_target(target_name)?;
                            let mut cvals = Vec::new();
                            self.append_forced_args(&mut cvals, &regs, call_args, depth)?;
                            regs[*dst] = self.dispatch_call(target, cvals, depth + 1)?;
                        }
                        SsaInst::CallClosure {
                            dst,
                            callee,
                            args: call_args,
                        } => {
                            let cval = self.force(regs[*callee].clone(), depth)?;
                            let (target_name, mut cvals) = resolve_closure_target(cval.clone())?;
                            let target = self.resolve_call_target(&target_name)?;
                            if cvals.len() + call_args.len() == call_target_arity(&target) {
                                self.append_forced_args(&mut cvals, &regs, call_args, depth)?;
                                regs[*dst] = self.dispatch_call(target, cvals, depth + 1)?;
                            } else {
                                // A closure applied to fewer or more arguments than its
                                // function takes, such as a curried lambda (Emet ADR 0079).
                                let args = call_args.iter().map(|r| regs[*r].clone()).collect();
                                regs[*dst] = self.call_packed_callback(cval, args, depth + 1)?;
                            }
                        }
                        SsaInst::AllocThunk { dst, cycle_mode } => {
                            let cell = Rc::new(RefCell::new(VmThunkState::Uninit));
                            // A `Blackhole` thunk is an explicit `lazy` thunk
                            // or a cyclic `where` binding (Emet ADR 0134).
                            regs[*dst] = match cycle_mode {
                                CycleMode::Blackhole | CycleMode::BlackholeAt(_) => {
                                    VmVal::Lazy(cell)
                                }
                                CycleMode::StrictCycleError => VmVal::Thunk(cell),
                            };
                        }
                        SsaInst::InitThunk {
                            slot,
                            func: tfunc,
                            captures,
                        } => {
                            let cap_vals: Vec<VmVal> =
                                captures.iter().map(|r| regs[*r].clone()).collect();
                            if let VmVal::Thunk(cell) | VmVal::Lazy(cell) = &regs[*slot] {
                                *cell.borrow_mut() = VmThunkState::Pending {
                                    func: tfunc.clone(),
                                    captures: cap_vals,
                                };
                            }
                        }
                        SsaInst::Force { dst, src } => {
                            regs[*dst] = self.force(regs[*src].clone(), depth)?;
                        }
                        SsaInst::CheckAssume { cond } => {
                            if self.config.assume_mode == AssumeMode::Check {
                                match self.force(regs[*cond].clone(), depth)? {
                                    VmVal::Bool(true) => {}
                                    VmVal::Bool(false) => {
                                        return Err(vm_err(
                                            "E04106",
                                            "runtime assume assertion failed",
                                        ));
                                    }
                                    _ => {
                                        return Err(vm_err(
                                            "E02101",
                                            "assume predicate must evaluate to Bool",
                                        ));
                                    }
                                }
                            }
                        }
                        SsaInst::Dup { src } => {
                            if let VmVal::Data { rc, .. } = &regs[*src] {
                                rc.inc();
                            }
                        }
                        SsaInst::Drop { src } => {
                            if let VmVal::Data { rc, .. } = &regs[*src] {
                                let _ = rc.dec_is_zero();
                            }
                        }
                        SsaInst::DropReuse { dst, src, .. } => {
                            if let VmVal::Data { rc, .. } = &regs[*src] {
                                let count = rc.get();
                                if count == 1 {
                                    regs[*dst] = VmVal::ReuseToken(rc.0.clone());
                                } else {
                                    let _ = rc.dec_is_zero();
                                    regs[*dst] = VmVal::Unit;
                                }
                            } else {
                                regs[*dst] = VmVal::Unit;
                            }
                        }
                        SsaInst::AllocLocal { reg } => {
                            if let VmVal::Data { rc, .. } = &mut regs[*reg] {
                                rc.0 = None;
                            }
                        }
                        SsaInst::Copy { dst, src } => {
                            regs[*dst] = regs[*src].clone();
                        }
                    }
                }

                match &bb.term {
                    SsaTerm::Br {
                        target,
                        args: bargs,
                    } => {
                        let next_vals: Vec<VmVal> =
                            bargs.iter().map(|r| regs[*r].clone()).collect();
                        let target_params = &func.blocks[*target].params;
                        for (pr, v) in target_params.iter().zip(next_vals) {
                            regs[*pr] = v;
                        }
                        bb_id = *target;
                    }
                    SsaTerm::CondBr {
                        cond,
                        then_target,
                        then_args,
                        else_target,
                        else_args,
                    } => {
                        let cond_val = self.force(regs[*cond].clone(), depth)?;
                        let take_then = matches!(cond_val, VmVal::Bool(true));
                        let (target, bargs) = if take_then {
                            (*then_target, then_args)
                        } else {
                            (*else_target, else_args)
                        };
                        let next_vals: Vec<VmVal> =
                            bargs.iter().map(|r| regs[*r].clone()).collect();
                        for (pr, v) in func.blocks[target].params.iter().zip(next_vals) {
                            regs[*pr] = v;
                        }
                        bb_id = target;
                    }
                    SsaTerm::TailCall {
                        func: target_name,
                        args: call_args,
                    } => {
                        let target = self.resolve_call_target(target_name)?;
                        let mut cvals = Vec::new();
                        self.append_forced_args(&mut cvals, &regs, call_args, depth)?;
                        self.tail_calls += 1;
                        let cvals = self.lists_for_builtin(&target, cvals, depth)?;
                        match target {
                            VmCallTarget::Function(function)
                                if cvals.is_empty() && function.params.is_empty() =>
                            {
                                return self.call_zero_arity(function, depth);
                            }
                            VmCallTarget::Function(function) => func = function,
                            VmCallTarget::BytesBuiltin(name) => {
                                return bytes::eval_builtin(name, &cvals);
                            }
                            VmCallTarget::PackedBuiltin(name, _) => {
                                return self.call_packed_builtin(name, &cvals, depth);
                            }
                            VmCallTarget::Intrinsic(intrinsic) => {
                                return self.call_intrinsic(intrinsic, cvals, depth);
                            }
                        }
                        args = cvals;
                        continue 'tail_loop;
                    }
                    SsaTerm::TailCallClosure {
                        callee,
                        args: call_args,
                    } => {
                        let cval = self.force(regs[*callee].clone(), depth)?;
                        let (target_name, mut cvals) = resolve_closure_target(cval)?;
                        let target = self.resolve_call_target(&target_name)?;
                        self.append_forced_args(&mut cvals, &regs, call_args, depth)?;
                        self.tail_calls += 1;
                        let cvals = self.lists_for_builtin(&target, cvals, depth)?;
                        match target {
                            VmCallTarget::Function(function) => func = function,
                            VmCallTarget::BytesBuiltin(name) => {
                                return bytes::eval_builtin(name, &cvals);
                            }
                            VmCallTarget::PackedBuiltin(name, _) => {
                                return self.call_packed_builtin(name, &cvals, depth);
                            }
                            VmCallTarget::Intrinsic(intrinsic) => {
                                return self.call_intrinsic(intrinsic, cvals, depth);
                            }
                        }
                        args = cvals;
                        continue 'tail_loop;
                    }
                    SsaTerm::Return { val } => {
                        return self.force(regs[*val].clone(), depth);
                    }
                    SsaTerm::TrapMatchFail => {
                        return Err(vm_err("E04105", "non-exhaustive pattern match at runtime"));
                    }
                    SsaTerm::Unreachable => {
                        return Err(vm_err("E04105", "reached unreachable mSSA block"));
                    }
                }
            }
        }
    }
}

fn vm_closure(func: &str, captures: Vec<VmVal>) -> VmVal {
    VmVal::Data {
        type_name: "__Closure".to_owned(),
        type_module: None,
        tag: 0,
        ctor_name: "__Closure".to_owned(),
        field_names: None,
        fields: std::iter::once(VmVal::Symbol(format!("__fn:{func}")))
            .chain(captures)
            .collect(),
        rc: VmRc::none(),
    }
}

fn vm_wrapper(name: &str, item: VmVal) -> VmVal {
    VmVal::Data {
        type_name: name.to_owned(),
        type_module: None,
        tag: 0,
        ctor_name: name.to_owned(),
        field_names: None,
        fields: vec![item].into(),
        rc: VmRc::none(),
    }
}

fn busy_feedback() -> (Rc<RefCell<VmThunkState>>, VmVal) {
    let cell = Rc::new(RefCell::new(VmThunkState::Busy));
    (Rc::clone(&cell), VmVal::Feedback(cell))
}

fn tie_feedback_pair(cell: &RefCell<VmThunkState>, pair: VmVal) -> Result<VmVal, Box<Diagnostic>> {
    if let VmVal::Tuple(items) = pair
        && items.len() == 2
    {
        let mut items = items.into_vec();
        let feedback = items.pop().expect("second tuple field");
        let value = items.pop().expect("first tuple field");
        let self_reference =
            matches!(&feedback, VmVal::Feedback(original) if std::ptr::eq(cell, original.as_ref()));
        if !self_reference {
            *cell.borrow_mut() = VmThunkState::Done(feedback);
        }
        Ok(value)
    } else {
        Err(vm_err("E02101", "loopA feedback is not a pair"))
    }
}

fn resolve_closure_target(val: VmVal) -> Result<(String, Vec<VmVal>), Box<Diagnostic>> {
    match val {
        VmVal::Symbol(s) if s.starts_with("__fn:") => {
            Ok((s.trim_start_matches("__fn:").to_owned(), Vec::new()))
        }
        VmVal::Data {
            ctor_name, fields, ..
        } if ctor_name == "__Closure" && !fields.is_empty() => {
            let mut it = fields.into_iter();
            let Some(VmVal::Symbol(s)) = it.next() else {
                return Err(vm_err("E02101", "corrupt closure value"));
            };
            if let Some(name) = s.strip_prefix("__fn:") {
                Ok((name.to_owned(), it.collect()))
            } else {
                Err(vm_err("E02101", "corrupt closure target symbol"))
            }
        }
        _ => Err(vm_err("E02101", "attempted to invoke non-function value")),
    }
}

/// The labels and the values of a structural record.
fn record_fields(record: VmVal) -> Result<(Vec<String>, Vec<VmVal>), Box<Diagnostic>> {
    match record {
        VmVal::Data {
            field_names: Some(names),
            fields,
            ..
        } => Ok((names, fields.into_vec())),
        _ => Err(vm_err("E02108", "record operation on non-record")),
    }
}

fn vm_err(code: &'static str, msg: impl Into<String>) -> Box<Diagnostic> {
    Box::new(Diagnostic::error(
        DiagnosticCode::from_static(code),
        Span::new("<vm>", 1, 1, ByteRange::new(0, 0)),
        msg,
    ))
}

fn lit_to_vm(lit: &CoreLit) -> VmVal {
    match lit {
        CoreLit::Unit => VmVal::Unit,
        CoreLit::Bool(b) => VmVal::Bool(*b),
        CoreLit::Nat(n) => VmVal::Nat(n.clone()),
        CoreLit::Int(i) => VmVal::Int(i.clone()),
        CoreLit::Rat(r) => VmVal::Rat(r.clone()),
        CoreLit::Floating(x) => VmVal::Floating(*x),
        CoreLit::Fixed { ty, value } => fixed_value(*ty, value.clone()),
        CoreLit::Char(c) => VmVal::Char(*c),
        CoreLit::String(s) => VmVal::String(s.clone()),
        CoreLit::Symbol(s) => VmVal::Symbol(s.clone()),
    }
}

fn value_to_vm(val: Value) -> VmVal {
    if let Some(bytes) = bytes_from_public_value(&val) {
        return VmVal::Bytes(bytes);
    }
    match val {
        Value::Unit => VmVal::Unit,
        Value::Bool(b) => VmVal::Bool(b),
        Value::Nat(n) => VmVal::Nat(n),
        Value::Int(i) => VmVal::Int(i),
        Value::Rat(r) => VmVal::Rat(r),
        Value::Float(x) => VmVal::Floating(Floating::Float(x)),
        Value::Double(x) => VmVal::Floating(Floating::Double(x)),
        Value::Char(c) => VmVal::Char(c),
        Value::String(s) => VmVal::String(s),
        Value::ByteString(bytes) => VmVal::ByteString(ByteSlice::new(bytes)),
        Value::Text(text) => VmVal::Text(TextSlice::new(text)),
        Value::Symbol(s) => VmVal::Symbol(s),
        Value::Tuple(xs) => VmVal::Tuple(xs.into_iter().map(value_to_vm).collect()),
        Value::List(xs) => VmVal::List(xs.into_iter().map(value_to_vm).collect()),
        Value::Data {
            type_name,
            ctor_name,
            type_module,
            fields,
            field_names,
        } => VmVal::Data {
            type_name,
            type_module,
            tag: 0,
            ctor_name,
            field_names,
            fields: fields.into_iter().map(value_to_vm).collect(),
            rc: VmRc::none(),
        },
        Value::Function(name) => VmVal::Symbol(format!("__fn:{name}")),
        Value::HostOpaque { type_tag, handle } => VmVal::HostOpaque { type_tag, handle },
    }
}

fn vm_to_value(val: VmVal) -> Value {
    match val {
        VmVal::Seq(tree) => Value::Data {
            type_name: "Seq".to_owned(),
            type_module: None,
            ctor_name: "Seq".to_owned(),
            field_names: None,
            fields: vec![Value::List(
                tree.to_vec().into_iter().map(vm_to_value).collect(),
            )],
        },
        VmVal::Bytes(bytes) => crate::runtime::bytes_to_value(bytes.as_slice()),
        VmVal::ByteString(bytes) => Value::ByteString(bytes.as_slice().to_vec()),
        VmVal::Text(text) => Value::Text(text.as_str().to_owned()),
        VmVal::Unit => Value::Unit,
        VmVal::Bool(b) => Value::Bool(b),
        VmVal::Nat(n) => Value::Nat(n),
        VmVal::Int(i) => Value::Int(i),
        VmVal::Rat(r) => Value::Rat(r),
        VmVal::Floating(x) => x.into(),
        VmVal::Char(c) => Value::Char(c),
        VmVal::String(s) => Value::String(s),
        VmVal::Symbol(s) => Value::Symbol(s),
        VmVal::HostOpaque { type_tag, handle } => Value::HostOpaque { type_tag, handle },
        VmVal::Tuple(xs) => Value::Tuple(xs.into_iter().map(vm_to_value).collect()),
        VmVal::List(xs) => Value::List(xs.into_iter().map(vm_to_value).collect()),
        VmVal::Data {
            type_name,
            type_module,
            ctor_name,
            field_names,
            fields,
            ..
        } => Value::Data {
            type_name,
            ctor_name,
            type_module,
            fields: fields.into_iter().map(vm_to_value).collect(),
            field_names,
        },
        VmVal::ReuseToken(_)
        | VmVal::Thunk(_)
        | VmVal::Feedback(_)
        | VmVal::Lazy(_)
        | VmVal::LazyCons(_) => Value::Unit,
    }
}

fn to_numeric(val: &VmVal) -> Option<NumericValue> {
    match val {
        VmVal::Nat(n) => Some(NumericValue::Nat(n.clone())),
        VmVal::Int(i) => Some(NumericValue::Int(i.clone())),
        VmVal::Rat(r) => Some(NumericValue::Rat(r.clone())),
        _ => None,
    }
}

fn map_num_err(err: NumericError) -> Box<Diagnostic> {
    let diagnostic = vm_err(err.code(), err.to_string());
    match err.help() {
        Some(help) => Box::new(diagnostic.with_help(help)),
        None => diagnostic,
    }
}

/// The value of an arithmetic operator whose result has the type `ty`. `None` for another
/// operator.
fn eval_fixed_prim(
    op: PrimOp,
    ty: FixedTy,
    args: &[VmVal],
) -> Option<Result<VmVal, Box<Diagnostic>>> {
    let op = match op {
        PrimOp::Neg => {
            let n = vm_int(args.first()?)?.negate();
            return Some(
                ty.in_range(n)
                    .map(|n| fixed_value(ty, n))
                    .map_err(fixed_err),
            );
        }
        PrimOp::Add => BinOp::Add,
        PrimOp::Sub => BinOp::Sub,
        PrimOp::Mul => BinOp::Mul,
        PrimOp::Mod => BinOp::Mod,
        PrimOp::Pow => BinOp::Pow,
        PrimOp::Div => {
            return Some(Err(vm_err(
                "E02101",
                format!("operator `/` has no result of type `{ty}`; use `div` or `quot`"),
            )));
        }
        _ => return None,
    };
    let [lhs, rhs] = args else {
        return None;
    };
    let result = ty.arithmetic(op, &vm_int(lhs)?, &vm_int(rhs)?);
    Some(result.map(|n| fixed_value(ty, n)).map_err(fixed_err))
}

/// The value of an operator on floating-point numbers. `None` for other operands and
/// operators.
fn eval_floating_prim(op: PrimOp, args: &[VmVal]) -> Option<Result<VmVal, Box<Diagnostic>>> {
    let (lhs, rhs) = match args {
        [VmVal::Floating(x)] if op == PrimOp::Neg => {
            return Some(Ok(VmVal::Floating(x.negate())));
        }
        [VmVal::Floating(lhs), VmVal::Floating(rhs)] => (*lhs, *rhs),
        _ => return None,
    };
    let result = match op {
        PrimOp::Add => Floating::arithmetic(BinOp::Add, lhs, rhs),
        PrimOp::Sub => Floating::arithmetic(BinOp::Sub, lhs, rhs),
        PrimOp::Mul => Floating::arithmetic(BinOp::Mul, lhs, rhs),
        PrimOp::Div => Floating::arithmetic(BinOp::Div, lhs, rhs),
        PrimOp::Mod | PrimOp::Pow => None,
        _ => return None,
    };
    Some(result.map(VmVal::Floating).ok_or_else(|| {
        let message = format!("operator `{op}` has no result for `{}`", lhs.width());
        vm_err("E02101", message)
    }))
}

fn not_an_integer(name: &str) -> Box<Diagnostic> {
    vm_err("E02101", format!("`{name}` requires integers"))
}

fn vm_int(val: &VmVal) -> Option<BigInt> {
    to_numeric(val)?.widen_to_int()
}

fn vm_rat(val: &VmVal) -> Result<BigRat, Box<Diagnostic>> {
    to_numeric(val)
        .map(|n| n.widen_to_rat())
        .ok_or_else(|| vm_err("E02101", "expected rational value"))
}

/// The value `n` of the type `ty`: a type without a sign has the values of `Nat`.
fn fixed_value(ty: FixedTy, n: BigInt) -> VmVal {
    if ty.signed {
        VmVal::Int(n)
    } else {
        VmVal::Nat(n.abs())
    }
}

fn fixed_err(err: FixedError) -> Box<Diagnostic> {
    match err {
        FixedError::Number(err) => map_num_err(err),
        err => vm_err("E04109", err.to_string()),
    }
}

fn eval_vm_prim(
    op: PrimOp,
    repr: OperandRepr,
    args: &[VmVal],
    meter: &mut impl WorkMeter,
) -> Result<VmVal, Box<Diagnostic>> {
    if let OperandRepr::Fixed { ty, .. } = repr
        && let Some(result) = eval_fixed_prim(op, ty, args)
    {
        return result;
    }
    if let Some(result) = eval_floating_prim(op, args) {
        return result;
    }
    if op == PrimOp::Neg {
        let Some(a) = args.first().and_then(to_numeric) else {
            return Err(vm_err("E02101", "unary `-` requires numeric operand"));
        };
        return match a {
            NumericValue::Nat(n) => Ok(VmVal::Int(BigInt::from_nat(n).negate())),
            NumericValue::Int(i) => Ok(VmVal::Int(i.negate())),
            NumericValue::Rat(r) => Ok(VmVal::Rat(r.negate())),
        };
    }

    let (Some(lhs), Some(rhs)) = (args.first(), args.get(1)) else {
        return Err(vm_err("E02101", "missing primitive operands"));
    };

    match op {
        PrimOp::Concat | PrimOp::ListAppend | PrimOp::UndecidedAppend => match (lhs, rhs) {
            (VmVal::String(a), VmVal::String(b)) => Ok(VmVal::String(format!("{a}{b}"))),
            (VmVal::List(a), VmVal::List(b)) => {
                let mut combined = a.to_vec();
                combined.extend(b.iter().cloned());
                Ok(VmVal::List(combined.into()))
            }
            _ => Err(vm_err("E02101", "`++` operands must match")),
        },
        PrimOp::Cons => match rhs {
            VmVal::List(tail) => {
                let mut out = Vec::with_capacity(1 + tail.len());
                out.push(lhs.clone());
                out.extend(tail.iter().cloned());
                Ok(VmVal::List(out.into()))
            }
            _ => Err(vm_err("E02101", "right operand of `:` must be List")),
        },
        PrimOp::Add | PrimOp::Sub | PrimOp::Mul | PrimOp::Div | PrimOp::Mod | PrimOp::Pow => {
            let (Some(a), Some(b)) = (to_numeric(lhs), to_numeric(rhs)) else {
                return Err(vm_err("E02101", "numeric operation on non-number"));
            };
            let value = match op {
                PrimOp::Add => a.checked_add(&b, meter),
                PrimOp::Sub => a.checked_sub(&b, meter),
                PrimOp::Mul => a.checked_mul(&b, meter),
                PrimOp::Div => a.checked_div(&b, meter),
                PrimOp::Mod => a.checked_rem(&b, meter),
                _ => a.checked_pow(&b, meter),
            };
            Ok(match value.map_err(map_num_err)? {
                NumericValue::Nat(n) => VmVal::Nat(n),
                NumericValue::Int(n) => VmVal::Int(n),
                NumericValue::Rat(n) => VmVal::Rat(n),
            })
        }
        PrimOp::Neg
        | PrimOp::Eq
        | PrimOp::Ne
        | PrimOp::Lt
        | PrimOp::Le
        | PrimOp::Gt
        | PrimOp::Ge
        | PrimOp::Compare => unreachable!("compared by `Vm::compare`"),
    }
}

/// What a comparison still has to look at.
enum VmComparison {
    Values(Box<(VmVal, VmVal)>),
    /// The order when everything before is equal.
    Rest(Ordering),
}

impl VmComparison {
    fn values(a: VmVal, b: VmVal) -> Self {
        Self::Values(Box::new((a, b)))
    }
}

/// Compares from the first element. `force` evaluates a value just before it is compared.
/// The pairs that are left are in a list, so deep values do not use the stack (Emet ADR
/// 0147).
fn compare_vm_vals(
    a: VmVal,
    b: VmVal,
    meter: &mut StepLimit,
    force: &mut dyn FnMut(VmVal) -> Result<VmVal, Box<Diagnostic>>,
) -> Result<Ordering, Box<Diagnostic>> {
    let mut pending = vec![VmComparison::values(a, b)];
    while let Some(next) = pending.pop() {
        let order = match next {
            VmComparison::Rest(order) => order,
            VmComparison::Values(pair) => {
                let (a, b) = *pair;
                compare_vm_heads(force(a)?, force(b)?, meter, &mut pending)?
            }
        };
        if order != Ordering::Equal {
            return Ok(order);
        }
    }
    Ok(Ordering::Equal)
}

/// Compares two evaluated values, except the values inside them, which it adds to `pending`.
fn compare_vm_heads(
    a: VmVal,
    b: VmVal,
    meter: &mut StepLimit,
    pending: &mut Vec<VmComparison>,
) -> Result<Ordering, Box<Diagnostic>> {
    fn all(
        pending: &mut Vec<VmComparison>,
        xs: impl IntoIterator<Item = VmVal, IntoIter: ExactSizeIterator>,
        ys: impl IntoIterator<Item = VmVal, IntoIter: ExactSizeIterator>,
    ) -> Result<Ordering, Box<Diagnostic>> {
        let pairs = xs.into_iter().zip(ys);
        let start = pending.len();
        pending.extend(pairs.map(|(x, y)| VmComparison::values(x, y)));
        pending[start..].reverse();
        Ok(Ordering::Equal)
    }
    if let (Some(na), Some(nb)) = (to_numeric(&a), to_numeric(&b)) {
        return na.checked_cmp(&nb, meter).map_err(map_num_err);
    }
    match (a, b) {
        (VmVal::Unit, VmVal::Unit) => Ok(Ordering::Equal),
        (VmVal::Bool(x), VmVal::Bool(y)) => Ok(x.cmp(&y)),
        (VmVal::Char(x), VmVal::Char(y)) => Ok(x.cmp(&y)),
        (VmVal::String(x), VmVal::String(y)) | (VmVal::Symbol(x), VmVal::Symbol(y)) => {
            Ok(x.cmp(&y))
        }
        (VmVal::Bytes(x), VmVal::Bytes(y)) | (VmVal::ByteString(x), VmVal::ByteString(y)) => {
            Ok(x.as_slice().cmp(y.as_slice()))
        }
        (VmVal::Text(x), VmVal::Text(y)) => Ok(x.as_str().cmp(y.as_str())),
        (VmVal::Bytes(x), b @ VmVal::Data { .. }) => {
            compare_vm_heads(bytes::as_vm_data(&x), b, meter, pending)
        }
        (a @ VmVal::Data { .. }, VmVal::Bytes(y)) => {
            compare_vm_heads(a, bytes::as_vm_data(&y), meter, pending)
        }
        (
            VmVal::HostOpaque {
                type_tag: t1,
                handle: h1,
            },
            VmVal::HostOpaque {
                type_tag: t2,
                handle: h2,
            },
        ) if t1 == t2 => Ok(h1.cmp(&h2)),
        (VmVal::Tuple(xs), VmVal::Tuple(ys)) if xs.len() == ys.len() => all(pending, xs, ys),
        (VmVal::List(xs), VmVal::List(ys)) => {
            pending.push(VmComparison::Rest(xs.len().cmp(&ys.len())));
            all(pending, xs, ys)
        }
        (a @ (VmVal::List(_) | VmVal::LazyCons(_)), b @ (VmVal::List(_) | VmVal::LazyCons(_))) => {
            match (split_vm_list(a), split_vm_list(b)) {
                (Some((x, xs)), Some((y, ys))) => {
                    pending.push(VmComparison::values(xs, ys));
                    pending.push(VmComparison::values(x, y));
                    Ok(Ordering::Equal)
                }
                (xs, ys) => Ok(xs.is_some().cmp(&ys.is_some())),
            }
        }
        (
            VmVal::Data {
                type_name: t1,
                type_module: m1,
                tag: tag1,
                fields: f1,
                ..
            },
            VmVal::Data {
                type_name: t2,
                type_module: m2,
                tag: tag2,
                fields: f2,
                ..
            },
        ) if t1 == t2 && m1 == m2 => {
            // The tag is the position of the constructor in the declaration.
            if tag1 != tag2 {
                Ok(tag1.cmp(&tag2))
            } else if t1 == "Down" && m1.is_none() {
                all(pending, f2, f1)
            } else {
                all(pending, f1, f2)
            }
        }
        (VmVal::Floating(x), VmVal::Floating(y)) => Ok(x.compare(y)),
        _ => Err(vm_err("E02101", "values are not comparable")),
    }
}

/// The first element and the rest of a list.
fn split_vm_list(list: VmVal) -> Option<(VmVal, VmVal)> {
    match list {
        VmVal::LazyCons(cell) => Some((*cell).clone()),
        VmVal::List(items) if !items.is_empty() => {
            let mut items = items.into_vec();
            let head = items.remove(0);
            Some((head, VmVal::List(items.into())))
        }
        _ => None,
    }
}

fn match_alt_tag(
    val: &VmVal,
    pat: &CoreAltTag,
    meter: &mut StepLimit,
) -> Result<bool, Box<Diagnostic>> {
    match (val, pat) {
        (VmVal::Bool(b), CoreAltTag::Ctor { ctor_name, .. }) => {
            Ok((*b && ctor_name == "True") || (!*b && ctor_name == "False"))
        }
        (
            VmVal::Data { ctor_name, .. },
            CoreAltTag::Ctor {
                ctor_name: target, ..
            },
        ) => Ok(ctor_name == target),
        (VmVal::Bytes(_), CoreAltTag::Ctor { ctor_name, .. }) => Ok(ctor_name == "Bytes"),
        (VmVal::Tuple(xs), CoreAltTag::Tuple { arity }) => Ok(xs.len() == *arity),
        (VmVal::List(xs), CoreAltTag::ListNil) => Ok(xs.is_empty()),
        (VmVal::List(xs), CoreAltTag::ListCons) => Ok(!xs.is_empty()),
        (VmVal::LazyCons(_), CoreAltTag::ListNil) => Ok(false),
        (VmVal::LazyCons(_), CoreAltTag::ListCons) => Ok(true),
        (v, CoreAltTag::Lit(lit)) => {
            let lv = lit_to_vm(lit);
            let order = compare_vm_vals(v.clone(), lv, meter, &mut Ok)?;
            Ok(order == Ordering::Equal)
        }
        _ => Ok(false),
    }
}

fn extract_alt_field(
    val: &VmVal,
    pat: &CoreAltTag,
    index: usize,
) -> Result<VmVal, Box<Diagnostic>> {
    match (val, pat) {
        (VmVal::Data { fields, .. }, CoreAltTag::Ctor { .. }) => fields
            .get(index)
            .cloned()
            .ok_or_else(|| vm_err("E04105", "constructor field index out of bounds")),
        (VmVal::Bytes(bytes), CoreAltTag::Ctor { ctor_name, .. })
            if ctor_name == "Bytes" && index == 0 =>
        {
            Ok(bytes::as_vm_list(bytes.as_slice()))
        }
        (VmVal::Tuple(items), CoreAltTag::Tuple { .. }) => items
            .get(index)
            .cloned()
            .ok_or_else(|| vm_err("E04105", "tuple element index out of bounds")),
        (VmVal::LazyCons(cell), CoreAltTag::ListCons) => match index {
            0 => Ok(cell.0.clone()),
            1 => Ok(cell.1.clone()),
            _ => Err(vm_err("E04105", "list cons field index out of bounds")),
        },
        (VmVal::List(items), CoreAltTag::ListCons) if !items.is_empty() => match index {
            0 => Ok(items[0].clone()),
            1 => Ok(VmVal::List(items[1..].to_vec().into())),
            _ => Err(vm_err("E04105", "list cons field index out of bounds")),
        },
        _ => Err(vm_err("E04105", "invalid field load for pattern")),
    }
}

/// Checks whether a `CoreProgram` has no unreferenced `PartialPure` elimination errors
/// (helper used in tests and compiler validation).
#[must_use]
pub fn ssa_program_has_tail_calls(program: &SsaProgram) -> bool {
    program.funcs.iter().any(|f| {
        f.blocks.iter().any(|bb| {
            matches!(
                bb.term,
                SsaTerm::TailCall { .. } | SsaTerm::TailCallClosure { .. }
            )
        })
    })
}

/// Unused helper guard to keep `BTreeSet` import clean if needed in future passes.
#[allow(dead_code)]
fn _collect_fn_names(program: &SsaProgram) -> BTreeSet<String> {
    program.funcs.iter().map(|f| f.name.clone()).collect()
}

#[cfg(test)]
mod packed_bytes_tests;

#[cfg(test)]
mod packed_types_tests;
