//! Pure-Rust WebAssembly binary emitter for `mSSA` programs.
//!
//! Emits standard WebAssembly (`\0asm\x01\x00\x00\x00`) with `i64`-tagged
//! value representation, bump allocation in linear memory, and optional
//! `return_call` (`0x12`) tail-call emission.

use std::collections::BTreeMap;

use crate::compiler::mcore::{CoreAltTag, CoreLit, PrimOp};
use crate::compiler::mssa::{SsaFunc, SsaInst, SsaProgram, SsaTerm};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};

const VALTYPE_I64: u8 = 0x7E;
const VALTYPE_I32: u8 = 0x7F;
const CODE_UNSUPPORTED_BUILTIN_TARGET: DiagnosticCode = DiagnosticCode::from_static("E09009");

/// Tail-call lowering mode for WebAssembly output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TailCallMode {
    #[default]
    ReturnCall,
    PlainCall,
}

/// WebAssembly target flavor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WasmFlavor {
    #[default]
    UnknownUnknown,
    WasiP1,
    ComponentCore,
}

/// Emits a valid WebAssembly binary module from an [`SsaProgram`].
pub fn emit_wasm(
    program: &SsaProgram,
    tail_mode: TailCallMode,
    flavor: WasmFlavor,
) -> Result<Vec<u8>, DiagnosticBag> {
    if flavor == WasmFlavor::ComponentCore {
        return Err(DiagnosticBag::new().with(Diagnostic::error(
            CODE_UNSUPPORTED_BUILTIN_TARGET,
            Span::new("<wasm>", 1, 1, ByteRange::new(0, 0)),
            "WebAssembly component-model (`wasm32-wasip2`) emission is not supported by the built-in compiler backend; use `--mimoid`, `--emetc`, or `--emit mcore-ir`",
        )));
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"\0asm\x01\x00\x00\x00");

    let mut fn_indices: BTreeMap<String, u32> = BTreeMap::new();
    for (idx, func) in program.funcs.iter().enumerate() {
        let wasm_idx = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        fn_indices.insert(func.name.clone(), wasm_idx);
    }

    let wasi_start =
        if flavor == WasmFlavor::WasiP1 && !program.funcs.iter().any(|f| f.name == "_start") {
            program
                .funcs
                .iter()
                .enumerate()
                .find(|(_, f)| f.name == "main")
                .map(|(idx, f)| (u32::try_from(idx + 1).unwrap_or(u32::MAX), f.params.len()))
        } else {
            None
        };

    // Build interned type table:
    // Type 0: alloc(size: i32) -> i32
    let mut types: Vec<(Vec<u8>, Vec<u8>)> = vec![(vec![VALTYPE_I32], vec![VALTYPE_I32])];
    let extra_start = usize::from(wasi_start.is_some());
    let mut fn_type_indices: Vec<u32> = Vec::with_capacity(program.funcs.len() + 1 + extra_start);
    fn_type_indices.push(0); // helper alloc at index 0

    for func in &program.funcs {
        let params = vec![VALTYPE_I64; func.params.len()];
        let results = vec![VALTYPE_I64];
        let tid = intern_type(&mut types, params, results);
        fn_type_indices.push(tid);
    }
    let start_wasm_idx = if wasi_start.is_some() {
        let start_tid = intern_type(&mut types, Vec::new(), Vec::new());
        let idx = u32::try_from(fn_type_indices.len()).unwrap_or(u32::MAX);
        fn_type_indices.push(start_tid);
        Some(idx)
    } else {
        None
    };

    // Section 1: Type
    let mut type_sec = Vec::new();
    write_uleb128(&mut type_sec, types.len() as u64);
    for (params, results) in &types {
        type_sec.push(0x60);
        write_uleb128(&mut type_sec, params.len() as u64);
        type_sec.extend_from_slice(params);
        write_uleb128(&mut type_sec, results.len() as u64);
        type_sec.extend_from_slice(results);
    }
    emit_section(&mut out, 1, &type_sec);

    // Section 3: Function
    let mut func_sec = Vec::new();
    write_uleb128(&mut func_sec, fn_type_indices.len() as u64);
    for tid in &fn_type_indices {
        write_uleb128(&mut func_sec, u64::from(*tid));
    }
    emit_section(&mut out, 3, &func_sec);

    // Section 5: Memory (min 1 page)
    let mut mem_sec = Vec::new();
    write_uleb128(&mut mem_sec, 1);
    mem_sec.push(0x00);
    write_uleb128(&mut mem_sec, 1);
    emit_section(&mut out, 5, &mem_sec);

    // Section 6: Global (heap pointer i32 = 1024, mutable)
    let mut global_sec = Vec::new();
    write_uleb128(&mut global_sec, 1);
    global_sec.push(VALTYPE_I32);
    global_sec.push(0x01); // mutable
    global_sec.push(0x41); // i32.const
    write_sleb128(&mut global_sec, 1024);
    global_sec.push(0x0B);
    emit_section(&mut out, 6, &global_sec);

    // Section 7: Export
    let mut exports: Vec<(&str, u8, u32)> = vec![("memory", 0x02, 0)];
    for (idx, func) in program.funcs.iter().enumerate() {
        if func.is_pub || func.name == "main" {
            exports.push((
                func.name.as_str(),
                0x00,
                u32::try_from(idx + 1).unwrap_or(u32::MAX),
            ));
        }
    }
    if let Some(start_idx) = start_wasm_idx {
        exports.push(("_start", 0x00, start_idx));
    }
    let mut export_sec = Vec::new();
    write_uleb128(&mut export_sec, exports.len() as u64);
    for (name, kind, idx) in exports {
        write_string(&mut export_sec, name);
        export_sec.push(kind);
        write_uleb128(&mut export_sec, u64::from(idx));
    }
    emit_section(&mut out, 7, &export_sec);

    // Section 10: Code
    let mut bodies: Vec<Vec<u8>> = Vec::with_capacity(program.funcs.len() + 1 + extra_start);
    bodies.push(emit_alloc_helper());
    for func in &program.funcs {
        bodies.push(emit_ssa_func_body(func, &fn_indices, tail_mode));
    }
    if let Some((main_idx, main_param_count)) = wasi_start {
        bodies.push(emit_wasi_start_body(main_idx, main_param_count));
    }
    let mut code_sec = Vec::new();
    write_uleb128(&mut code_sec, bodies.len() as u64);
    for body in &bodies {
        write_uleb128(&mut code_sec, body.len() as u64);
        code_sec.extend_from_slice(body);
    }
    emit_section(&mut out, 10, &code_sec);

    // Custom section distinguishing WASI preview1 builds even without `main`.
    if flavor == WasmFlavor::WasiP1 {
        let mut custom_sec = Vec::new();
        write_string(&mut custom_sec, "emet.target");
        custom_sec.extend_from_slice(b"wasm32-wasip1");
        emit_section(&mut out, 0, &custom_sec);
    }

    Ok(out)
}

fn emit_wasi_start_body(main_wasm_idx: u32, main_param_count: usize) -> Vec<u8> {
    let mut code = Vec::new();
    write_uleb128(&mut code, 0); // 0 local declaration groups
    for _ in 0..main_param_count {
        code.push(0x42); // i64.const
        write_sleb128(&mut code, 0);
    }
    code.push(0x10); // call
    write_uleb128(&mut code, u64::from(main_wasm_idx));
    code.push(0x1A); // drop
    code.push(0x0B); // end
    code
}

fn emit_alloc_helper() -> Vec<u8> {
    // param 0: size (i32), local 1: ptr (i32)
    let mut code = Vec::new();
    write_uleb128(&mut code, 1); // 1 local group
    write_uleb128(&mut code, 1); // count 1
    code.push(VALTYPE_I32);
    // ptr = global.get 0
    code.push(0x23);
    write_uleb128(&mut code, 0);
    code.push(0x21);
    write_uleb128(&mut code, 1);
    // global.set 0 (ptr + ((size + 7) & !7))
    code.push(0x23);
    write_uleb128(&mut code, 0);
    code.push(0x20);
    write_uleb128(&mut code, 0);
    code.push(0x41);
    write_sleb128(&mut code, 7);
    code.push(0x6A); // i32.add
    code.push(0x41);
    write_sleb128(&mut code, -8);
    code.push(0x71); // i32.and
    code.push(0x6A); // i32.add
    code.push(0x24);
    write_uleb128(&mut code, 0);
    // return ptr
    code.push(0x20);
    write_uleb128(&mut code, 1);
    code.push(0x0B);
    code
}

fn emit_ssa_func_body(
    func: &SsaFunc,
    fn_indices: &BTreeMap<String, u32>,
    tail_mode: TailCallMode,
) -> Vec<u8> {
    let mut code = Vec::new();
    let num_params = func.params.len();
    let extra_locals = func.num_vregs.saturating_sub(num_params) + 1; // +1 for block dispatcher
    let dispatch_local = u32::try_from(func.num_vregs.max(num_params)).unwrap_or(0);

    // Local declarations: extra_locals of i64 + 1 i32 block index
    write_uleb128(&mut code, 2);
    write_uleb128(&mut code, extra_locals as u64);
    code.push(VALTYPE_I64);
    write_uleb128(&mut code, 1);
    code.push(VALTYPE_I32);

    // Simple block dispatcher loop for CFG blocks:
    // loop {
    //   if dispatch == bb_id { ... }
    // }
    // Initialize dispatch_local = 0 (entry block).
    code.push(0x41);
    write_sleb128(&mut code, 0);
    code.push(0x21);
    write_uleb128(&mut code, u64::from(dispatch_local));

    code.push(0x03); // loop
    code.push(0x40); // void

    for bb in &func.blocks {
        // if (dispatch_local == bb.id) { body }
        code.push(0x20);
        write_uleb128(&mut code, u64::from(dispatch_local));
        code.push(0x41);
        write_sleb128(&mut code, i64::try_from(bb.id).unwrap_or(0));
        code.push(0x46); // i32.eq
        code.push(0x04); // if
        code.push(0x40); // void

        for inst in &bb.insts {
            emit_inst(&mut code, inst, fn_indices);
        }
        emit_term(
            &mut code,
            &bb.term,
            func,
            fn_indices,
            tail_mode,
            dispatch_local,
        );

        code.push(0x0B); // end if
    }

    code.push(0x0B); // end loop
    // Fallback return 0 (i64)
    code.push(0x42);
    write_sleb128(&mut code, 0);
    code.push(0x0B); // end func
    code
}

fn emit_inst(code: &mut Vec<u8>, inst: &SsaInst, fn_indices: &BTreeMap<String, u32>) {
    match inst {
        SsaInst::ConstLit { dst, lit } => {
            let imm = match lit {
                CoreLit::Unit => 0i64,
                CoreLit::Bool(b) => i64::from(*b),
                CoreLit::Nat(n) => i64::try_from(n.to_u64().unwrap_or(0)).unwrap_or(0),
                CoreLit::Int(i) => {
                    let mag = i64::try_from(i.magnitude().to_u64().unwrap_or(0)).unwrap_or(0);
                    if i.is_neg() { -mag } else { mag }
                }
                CoreLit::Char(c) => i64::from(u32::from(*c)),
                CoreLit::Rat(_) | CoreLit::String(_) | CoreLit::Symbol(_) => 0,
            };
            code.push(0x42); // i64.const
            write_sleb128(code, imm);
            code.push(0x21); // local.set
            write_uleb128(code, *dst as u64);
        }
        SsaInst::Prim { dst, op, args } => {
            if *op == PrimOp::Neg {
                code.push(0x42);
                write_sleb128(code, 0);
                if let Some(&arg) = args.first() {
                    code.push(0x20);
                    write_uleb128(code, arg as u64);
                } else {
                    code.push(0x42);
                    write_sleb128(code, 0);
                }
                code.push(0x7D); // i64.sub
                code.push(0x21);
                write_uleb128(code, *dst as u64);
                return;
            }
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                code.push(0x42);
                write_sleb128(code, 0);
                code.push(0x21);
                write_uleb128(code, *dst as u64);
                return;
            };
            code.push(0x20);
            write_uleb128(code, a as u64);
            code.push(0x20);
            write_uleb128(code, b as u64);
            match op {
                PrimOp::Add => code.push(0x7C), // i64.add
                PrimOp::Sub => code.push(0x7D), // i64.sub
                PrimOp::Mul => code.push(0x7E), // i64.mul
                PrimOp::Div => code.push(0x7F), // i64.div_s
                PrimOp::Mod => code.push(0x81), // i64.rem_s
                PrimOp::Eq => {
                    code.push(0x51); // i64.eq
                    code.push(0xAD); // i64.extend_i32_s
                }
                PrimOp::Ne => {
                    code.push(0x52); // i64.ne
                    code.push(0xAD);
                }
                PrimOp::Lt => {
                    code.push(0x53); // i64.lt_s
                    code.push(0xAD);
                }
                PrimOp::Le => {
                    code.push(0x57); // i64.le_s
                    code.push(0xAD);
                }
                PrimOp::Gt => {
                    code.push(0x55); // i64.gt_s
                    code.push(0xAD);
                }
                PrimOp::Ge => {
                    code.push(0x59); // i64.ge_s
                    code.push(0xAD);
                }
                PrimOp::Pow | PrimOp::Concat | PrimOp::Cons => {
                    code.push(0x1A); // drop
                    code.push(0x1A); // drop
                    code.push(0x42);
                    write_sleb128(code, 0);
                }
                PrimOp::Neg => unreachable!(),
            }
            code.push(0x21);
            write_uleb128(code, *dst as u64);
        }
        SsaInst::AllocCon {
            dst, tag, fields, ..
        } => {
            // Allocate (1 + fields.len()) * 8 bytes via helper 0, store tag and fields.
            let byte_size = i64::try_from((1 + fields.len()) * 8).unwrap_or(8);
            code.push(0x41);
            write_sleb128(code, byte_size);
            code.push(0x10); // call 0 (alloc)
            write_uleb128(code, 0);
            code.push(0xA7); // wrap? no, alloc returns i32, extend to i64:
            // Wait: alloc returns i32! Use i64.extend_i32_u (0xAE) to store in dst i64 local.
            code.pop();
            code.push(0xAE);
            code.push(0x21);
            write_uleb128(code, *dst as u64);
            // Store tag at offset 0
            code.push(0x20);
            write_uleb128(code, *dst as u64);
            code.push(0xA7); // i32.wrap_i64
            code.push(0x42);
            write_sleb128(code, i64::from(*tag));
            code.push(0x37); // i64.store
            code.push(0x03);
            write_uleb128(code, 0);
            for (idx, fld) in fields.iter().enumerate() {
                code.push(0x20);
                write_uleb128(code, *dst as u64);
                code.push(0xA7);
                code.push(0x20);
                write_uleb128(code, *fld as u64);
                code.push(0x37);
                code.push(0x03);
                write_uleb128(code, ((idx + 1) * 8) as u64);
            }
        }
        SsaInst::Call { dst, func, args } => {
            if let Some(&fidx) = fn_indices.get(func) {
                for a in args {
                    code.push(0x20);
                    write_uleb128(code, *a as u64);
                }
                code.push(0x10); // call
                write_uleb128(code, u64::from(fidx));
            } else {
                code.push(0x42);
                write_sleb128(code, 0);
            }
            code.push(0x21);
            write_uleb128(code, *dst as u64);
        }
        SsaInst::CheckAlt { dst, src, pat } => {
            match pat {
                CoreAltTag::Ctor { tag, .. } => {
                    code.push(0x20);
                    write_uleb128(code, *src as u64);
                    code.push(0xA7); // i32.wrap_i64
                    code.push(0x29); // i64.load
                    code.push(0x03);
                    write_uleb128(code, 0);
                    code.push(0x42);
                    write_sleb128(code, i64::from(*tag));
                    code.push(0x51); // i64.eq
                    code.push(0xAD); // i64.extend_i32_s
                }
                _ => {
                    code.push(0x42);
                    write_sleb128(code, 1);
                }
            }
            code.push(0x21);
            write_uleb128(code, *dst as u64);
        }
        SsaInst::LoadField {
            dst, src, index, ..
        } => {
            code.push(0x20);
            write_uleb128(code, *src as u64);
            code.push(0xA7);
            code.push(0x29); // i64.load
            code.push(0x03);
            write_uleb128(code, ((index + 1) * 8) as u64);
            code.push(0x21);
            write_uleb128(code, *dst as u64);
        }
        SsaInst::Copy { dst, src } | SsaInst::Force { dst, src } => {
            code.push(0x20);
            write_uleb128(code, *src as u64);
            code.push(0x21);
            write_uleb128(code, *dst as u64);
        }
        SsaInst::AllocTuple { dst, .. }
        | SsaInst::AllocList { dst, .. }
        | SsaInst::FieldGet { dst, .. }
        | SsaInst::CallClosure { dst, .. }
        | SsaInst::AllocThunk { dst, .. } => {
            code.push(0x42);
            write_sleb128(code, 0);
            code.push(0x21);
            write_uleb128(code, *dst as u64);
        }
        SsaInst::InitThunk { .. }
        | SsaInst::CheckAssume { .. }
        | SsaInst::Dup { .. }
        | SsaInst::Drop { .. } => {}
    }
}

fn emit_term(
    code: &mut Vec<u8>,
    term: &SsaTerm,
    func: &SsaFunc,
    fn_indices: &BTreeMap<String, u32>,
    tail_mode: TailCallMode,
    dispatch_local: u32,
) {
    match term {
        SsaTerm::Br { target, args } => {
            for (pr, arg) in func.blocks[*target].params.iter().zip(args.iter()) {
                code.push(0x20);
                write_uleb128(code, *arg as u64);
                code.push(0x21);
                write_uleb128(code, *pr as u64);
            }
            code.push(0x41);
            write_sleb128(code, i64::try_from(*target).unwrap_or(0));
            code.push(0x21);
            write_uleb128(code, u64::from(dispatch_local));
            code.push(0x0C); // br 1 (back to loop)
            write_uleb128(code, 1);
        }
        SsaTerm::CondBr {
            cond,
            then_target,
            then_args,
            else_target,
            else_args,
        } => {
            code.push(0x20);
            write_uleb128(code, *cond as u64);
            code.push(0x42);
            write_sleb128(code, 0);
            code.push(0x52); // i64.ne
            code.push(0x04); // if
            code.push(0x40);
            for (pr, arg) in func.blocks[*then_target]
                .params
                .iter()
                .zip(then_args.iter())
            {
                code.push(0x20);
                write_uleb128(code, *arg as u64);
                code.push(0x21);
                write_uleb128(code, *pr as u64);
            }
            code.push(0x41);
            write_sleb128(code, i64::try_from(*then_target).unwrap_or(0));
            code.push(0x21);
            write_uleb128(code, u64::from(dispatch_local));
            code.push(0x05); // else
            for (pr, arg) in func.blocks[*else_target]
                .params
                .iter()
                .zip(else_args.iter())
            {
                code.push(0x20);
                write_uleb128(code, *arg as u64);
                code.push(0x21);
                write_uleb128(code, *pr as u64);
            }
            code.push(0x41);
            write_sleb128(code, i64::try_from(*else_target).unwrap_or(0));
            code.push(0x21);
            write_uleb128(code, u64::from(dispatch_local));
            code.push(0x0B); // end if
            code.push(0x0C); // br 1 (back to loop)
            write_uleb128(code, 1);
        }
        SsaTerm::TailCall { func: target, args } => {
            if let Some(&fidx) = fn_indices.get(target) {
                for a in args {
                    code.push(0x20);
                    write_uleb128(code, *a as u64);
                }
                match tail_mode {
                    TailCallMode::ReturnCall => code.push(0x12), // return_call
                    TailCallMode::PlainCall => {
                        code.push(0x10); // call
                    }
                }
                write_uleb128(code, u64::from(fidx));
                if tail_mode == TailCallMode::PlainCall {
                    code.push(0x0F); // return
                }
            } else {
                code.push(0x42);
                write_sleb128(code, 0);
                code.push(0x0F);
            }
        }
        SsaTerm::TailCallClosure { .. } => {
            code.push(0x42);
            write_sleb128(code, 0);
            code.push(0x0F);
        }
        SsaTerm::Return { val } => {
            code.push(0x20);
            write_uleb128(code, *val as u64);
            code.push(0x0F); // return
        }
        SsaTerm::TrapMatchFail | SsaTerm::Unreachable => {
            code.push(0x00); // unreachable
        }
    }
}

fn intern_type(types: &mut Vec<(Vec<u8>, Vec<u8>)>, params: Vec<u8>, results: Vec<u8>) -> u32 {
    if let Some(pos) = types
        .iter()
        .position(|(p, r)| p == &params && r == &results)
    {
        return u32::try_from(pos).unwrap_or(u32::MAX);
    }
    let idx = u32::try_from(types.len()).unwrap_or(u32::MAX);
    types.push((params, results));
    idx
}

fn emit_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    write_uleb128(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    write_uleb128(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn write_uleb128(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

fn write_sleb128(out: &mut Vec<u8>, mut val: i64) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}
