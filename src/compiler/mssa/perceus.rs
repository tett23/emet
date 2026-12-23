//! Perceus reference counting (`Dup`/`Drop`), drop-reuse (`DropReuse`/
//! `AllocConReuse`), and non-escaping local allocation passes on `mSSA`
//! (Emet ADR 0088).

use std::collections::{BTreeMap, BTreeSet};

use super::{CoreAltTag, CtorMeta, PerceusStats, SsaBlock, SsaFunc, SsaInst, SsaTerm, VReg};

/// Runs Perceus RC, drop-reuse, and non-escaping local allocation passes on `func`.
pub(super) fn run_perceus_passes(
    func: &mut SsaFunc,
    ctors: &BTreeMap<String, CtorMeta>,
    stats: &mut PerceusStats,
) {
    // 1. Insert Dup for shared heap uses and Drop for dead scrutinees/allocations.
    insert_rc_ops(func, stats);

    // 2. Pair dead Case scrutinees with matching-arity AllocCon into DropReuse + AllocConReuse.
    insert_drop_reuse(func, ctors, stats);

    // 3. Mark non-escaping allocations with AllocLocal.
    insert_local_allocs(func, stats);
}

fn inst_uses(inst: &SsaInst) -> Vec<VReg> {
    match inst {
        SsaInst::ConstLit { .. }
        | SsaInst::AllocThunk { .. }
        | SsaInst::Dup { .. }
        | SsaInst::Drop { .. }
        | SsaInst::AllocLocal { .. } => Vec::new(),
        SsaInst::Prim { args, .. }
        | SsaInst::AllocCon { fields: args, .. }
        | SsaInst::AllocTuple { items: args, .. }
        | SsaInst::AllocList { items: args, .. }
        | SsaInst::Call { args, .. } => args.clone(),
        SsaInst::AllocConReuse { token, fields, .. } => {
            let mut v = Vec::with_capacity(1 + fields.len());
            v.push(*token);
            v.extend(fields);
            v
        }
        SsaInst::CallClosure { callee, args, .. } => {
            let mut v = Vec::with_capacity(1 + args.len());
            v.push(*callee);
            v.extend(args);
            v
        }
        SsaInst::InitThunk { slot, captures, .. } => {
            let mut v = Vec::with_capacity(1 + captures.len());
            v.push(*slot);
            v.extend(captures);
            v
        }
        SsaInst::RecordSet { src, value, .. } => vec![*src, *value],
        SsaInst::FieldGet { src, .. }
        | SsaInst::RecordRest { src, .. }
        | SsaInst::CheckAlt { src, .. }
        | SsaInst::LoadField { src, .. }
        | SsaInst::Force { src, .. }
        | SsaInst::CheckAssume { cond: src }
        | SsaInst::Copy { src, .. }
        | SsaInst::DropReuse { src, .. } => vec![*src],
    }
}

fn inst_def(inst: &SsaInst) -> Option<VReg> {
    match inst {
        SsaInst::ConstLit { dst, .. }
        | SsaInst::Prim { dst, .. }
        | SsaInst::AllocCon { dst, .. }
        | SsaInst::AllocConReuse { dst, .. }
        | SsaInst::AllocTuple { dst, .. }
        | SsaInst::AllocList { dst, .. }
        | SsaInst::FieldGet { dst, .. }
        | SsaInst::RecordSet { dst, .. }
        | SsaInst::RecordRest { dst, .. }
        | SsaInst::CheckAlt { dst, .. }
        | SsaInst::LoadField { dst, .. }
        | SsaInst::Call { dst, .. }
        | SsaInst::CallClosure { dst, .. }
        | SsaInst::AllocThunk { dst, .. }
        | SsaInst::Force { dst, .. }
        | SsaInst::Copy { dst, .. }
        | SsaInst::DropReuse { dst, .. } => Some(*dst),
        SsaInst::InitThunk { .. }
        | SsaInst::CheckAssume { .. }
        | SsaInst::Dup { .. }
        | SsaInst::Drop { .. }
        | SsaInst::AllocLocal { .. } => None,
    }
}

fn term_uses(term: &SsaTerm) -> Vec<VReg> {
    match term {
        SsaTerm::Br { args, .. } | SsaTerm::TailCall { args, .. } => args.clone(),
        SsaTerm::CondBr {
            cond,
            then_args,
            else_args,
            ..
        } => {
            let mut v = Vec::with_capacity(1 + then_args.len() + else_args.len());
            v.push(*cond);
            v.extend(then_args);
            v.extend(else_args);
            v
        }
        SsaTerm::TailCallClosure { callee, args } => {
            let mut v = Vec::with_capacity(1 + args.len());
            v.push(*callee);
            v.extend(args);
            v
        }
        SsaTerm::Return { val } => vec![*val],
        SsaTerm::TrapMatchFail | SsaTerm::Unreachable => Vec::new(),
    }
}

fn term_succs(term: &SsaTerm) -> Vec<usize> {
    match term {
        SsaTerm::Br { target, .. } => vec![*target],
        SsaTerm::CondBr {
            then_target,
            else_target,
            ..
        } => vec![*then_target, *else_target],
        SsaTerm::TailCall { .. }
        | SsaTerm::TailCallClosure { .. }
        | SsaTerm::Return { .. }
        | SsaTerm::TrapMatchFail
        | SsaTerm::Unreachable => Vec::new(),
    }
}

fn compute_liveness(func: &SsaFunc) -> (Vec<BTreeSet<VReg>>, Vec<BTreeSet<VReg>>) {
    let n = func.blocks.len();
    let mut live_in = vec![BTreeSet::new(); n];
    let mut live_out = vec![BTreeSet::new(); n];

    loop {
        let mut changed = false;
        for bb_idx in (0..n).rev() {
            let bb = &func.blocks[bb_idx];
            let mut out = BTreeSet::new();
            for succ in term_succs(&bb.term) {
                if succ < n {
                    out.extend(&live_in[succ]);
                }
            }
            let mut cur = out.clone();
            cur.extend(term_uses(&bb.term));
            for inst in bb.insts.iter().rev() {
                if let Some(d) = inst_def(inst) {
                    cur.remove(&d);
                }
                cur.extend(inst_uses(inst));
            }
            for p in &bb.params {
                cur.remove(p);
            }
            if out != live_out[bb_idx] || cur != live_in[bb_idx] {
                live_out[bb_idx] = out;
                live_in[bb_idx] = cur;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (live_in, live_out)
}

fn compute_block_live_after(bb: &SsaBlock, live_out: &BTreeSet<VReg>) -> Vec<BTreeSet<VReg>> {
    let m = bb.insts.len();
    let mut after = vec![BTreeSet::new(); m];
    let mut cur = live_out.clone();
    cur.extend(term_uses(&bb.term));
    for i in (0..m).rev() {
        after[i] = cur.clone();
        if let Some(d) = inst_def(&bb.insts[i]) {
            cur.remove(&d);
        }
        cur.extend(inst_uses(&bb.insts[i]));
    }
    after
}

fn insert_rc_ops(func: &mut SsaFunc, stats: &mut PerceusStats) {
    // Count existing Dup/Drop instructions first.
    for bb in &func.blocks {
        for inst in &bb.insts {
            match inst {
                SsaInst::Dup { .. } => stats.dup_count += 1,
                SsaInst::Drop { .. } => stats.drop_count += 1,
                _ => {}
            }
        }
    }

    let (_, live_out) = compute_liveness(func);

    // Identify VRegs that hold heap values (AllocCon, AllocTuple, AllocList, LoadField, params).
    let mut heap_regs: BTreeSet<VReg> = func.params.iter().copied().collect();
    for bb in &func.blocks {
        heap_regs.extend(bb.params.iter().copied());
        for inst in &bb.insts {
            match inst {
                SsaInst::AllocCon { dst, .. }
                | SsaInst::AllocConReuse { dst, .. }
                | SsaInst::AllocTuple { dst, .. }
                | SsaInst::AllocList { dst, .. }
                | SsaInst::LoadField { dst, .. }
                | SsaInst::FieldGet { dst, .. }
                | SsaInst::RecordSet { dst, .. }
                | SsaInst::RecordRest { dst, .. }
                | SsaInst::Call { dst, .. }
                | SsaInst::CallClosure { dst, .. }
                | SsaInst::Force { dst, .. } => {
                    heap_regs.insert(*dst);
                }
                SsaInst::Copy { dst, src } if heap_regs.contains(src) => {
                    heap_regs.insert(*dst);
                }
                _ => {}
            }
        }
    }

    for (bb_idx, bb) in func.blocks.iter_mut().enumerate() {
        let after = compute_block_live_after(bb, &live_out[bb_idx]);
        let mut new_insts = Vec::with_capacity(bb.insts.len() + 4);
        let mut already_duped: BTreeSet<VReg> = BTreeSet::new();

        for (i, inst) in bb.insts.iter().enumerate() {
            if let SsaInst::Dup { src } = inst {
                already_duped.insert(*src);
                new_insts.push(inst.clone());
                continue;
            }

            // Before consuming a heap VReg in Call/Alloc/etc., Dup if it remains live afterward.
            let consumes_args = match inst {
                SsaInst::Call { args, .. }
                | SsaInst::AllocCon { fields: args, .. }
                | SsaInst::AllocTuple { items: args, .. }
                | SsaInst::AllocList { items: args, .. } => Some(args.as_slice()),
                SsaInst::CallClosure { args, .. } => Some(args.as_slice()),
                SsaInst::RecordSet { value, .. } => Some(std::slice::from_ref(value)),
                _ => None,
            };
            if let Some(args) = consumes_args {
                for &arg in args {
                    if heap_regs.contains(&arg)
                        && after[i].contains(&arg)
                        && !already_duped.contains(&arg)
                    {
                        new_insts.push(SsaInst::Dup { src: arg });
                        stats.dup_count += 1;
                    }
                }
                already_duped.clear();
            }

            new_insts.push(inst.clone());

            // Drop dead scrutinees after their last LoadField (or CheckAlt if 0-arity).
            if let SsaInst::LoadField { src, .. } = inst
                && heap_regs.contains(src)
                && !after[i].contains(src)
            {
                // Avoid duplicate Drop if one immediately follows.
                let next_is_drop = bb
                    .insts
                    .get(i + 1)
                    .is_some_and(|n| matches!(n, SsaInst::Drop { src: s } if s == src));
                if !next_is_drop {
                    new_insts.push(SsaInst::Drop { src: *src });
                    stats.drop_count += 1;
                }
            }
        }

        // Before terminator args, Dup any heap arg that is used multiple times in the terminator.
        let tuses = term_uses(&bb.term);
        let mut seen_term = BTreeSet::new();
        for u in tuses {
            if !seen_term.insert(u) && heap_regs.contains(&u) {
                new_insts.push(SsaInst::Dup { src: u });
                stats.dup_count += 1;
            }
        }

        bb.insts = new_insts;
    }
}

fn insert_drop_reuse(
    func: &mut SsaFunc,
    ctors: &BTreeMap<String, CtorMeta>,
    stats: &mut PerceusStats,
) {
    let (_, live_out) = compute_liveness(func);

    // A VReg is statically unique if it is freshly allocated in this function and never Dup'd.
    let mut duped_regs = BTreeSet::new();
    let mut local_fresh_allocs = BTreeSet::new();
    for bb in &func.blocks {
        for inst in &bb.insts {
            match inst {
                SsaInst::Dup { src } => {
                    duped_regs.insert(*src);
                }
                SsaInst::AllocCon { dst, .. }
                | SsaInst::AllocTuple { dst, .. }
                | SsaInst::AllocList { dst, .. } => {
                    local_fresh_allocs.insert(*dst);
                }
                _ => {}
            }
        }
    }

    // Compute predecessor counts so we only push reuse tokens into blocks dominated by `bb_idx`.
    let n_blocks = func.blocks.len();
    let mut pred_counts = vec![0usize; n_blocks];
    for bb in &func.blocks {
        for s in term_succs(&bb.term) {
            if s < n_blocks {
                pred_counts[s] += 1;
            }
        }
    }

    let mut cross_alloc_rewrites: BTreeMap<(usize, usize), (VReg, bool)> = BTreeMap::new();
    let mut cross_drop_reuse: BTreeMap<(usize, usize), (VReg, VReg, usize, bool)> = BTreeMap::new();
    let mut cross_remove_drops: BTreeSet<(usize, usize)> = BTreeSet::new();

    for bb_idx in 0..n_blocks {
        let after = compute_block_live_after(&func.blocks[bb_idx], &live_out[bb_idx]);
        let len = func.blocks[bb_idx].insts.len();
        let mut used_scrutinees: BTreeSet<VReg> = BTreeSet::new();

        for i in 0..len {
            let SsaInst::LoadField {
                src: scrut,
                pat: CoreAltTag::Ctor { ctor_name, .. },
                ..
            } = &func.blocks[bb_idx].insts[i]
            else {
                continue;
            };
            let scrut = *scrut;
            if used_scrutinees.contains(&scrut) {
                continue;
            }
            let has_later_load = (i + 1..len).any(|j| {
                matches!(&func.blocks[bb_idx].insts[j], SsaInst::LoadField { src, .. } if *src == scrut)
            });
            if has_later_load || after[i].contains(&scrut) {
                continue;
            }
            let arity = ctors.get(ctor_name).map_or(0, |m| m.arity);
            if arity == 0 {
                continue;
            }

            // 1. Try same-block AllocCon first.
            let mut targets: Vec<(usize, usize)> = Vec::new();
            for (j, inst) in func.blocks[bb_idx].insts.iter().enumerate().skip(i + 1) {
                if !cross_alloc_rewrites.contains_key(&(bb_idx, j))
                    && let SsaInst::AllocCon { fields, .. } = inst
                    && fields.len() == arity
                {
                    targets.push((bb_idx, j));
                    break;
                }
            }

            // 2. If none in the same block, search forward through single-predecessor successor branches.
            if targets.is_empty() {
                let mut visited = BTreeSet::new();
                let mut stack = term_succs(&func.blocks[bb_idx].term);
                while let Some(succ) = stack.pop() {
                    if succ >= n_blocks || pred_counts[succ] != 1 || !visited.insert(succ) {
                        continue;
                    }
                    let mut found_in_succ = false;
                    for (j, inst) in func.blocks[succ].insts.iter().enumerate() {
                        if !cross_alloc_rewrites.contains_key(&(succ, j))
                            && let SsaInst::AllocCon { fields, .. } = inst
                            && fields.len() == arity
                        {
                            targets.push((succ, j));
                            found_in_succ = true;
                            break;
                        }
                    }
                    if !found_in_succ {
                        stack.extend(term_succs(&func.blocks[succ].term));
                    }
                }
            }

            if targets.is_empty() {
                continue;
            }

            let tok = func.num_vregs;
            func.num_vregs += 1;
            let static_unique = local_fresh_allocs.contains(&scrut) && !duped_regs.contains(&scrut);

            if let Some(SsaInst::Drop { src }) = func.blocks[bb_idx].insts.get(i + 1)
                && *src == scrut
            {
                cross_remove_drops.insert((bb_idx, i + 1));
            }

            used_scrutinees.insert(scrut);
            cross_drop_reuse.insert((bb_idx, i), (tok, scrut, arity, static_unique));
            stats.drop_reuse_count += 1;
            for (t_bb, t_idx) in targets {
                cross_alloc_rewrites.insert((t_bb, t_idx), (tok, static_unique));
                stats.reuse_allocs += 1;
                if static_unique {
                    stats.static_unique_reuses += 1;
                }
            }
        }
    }

    if cross_drop_reuse.is_empty() {
        return;
    }

    for (bb_idx, bb) in func.blocks.iter_mut().enumerate() {
        let old_insts = std::mem::take(&mut bb.insts);
        let mut new_insts = Vec::with_capacity(old_insts.len() + 2);
        for (i, inst) in old_insts.into_iter().enumerate() {
            if cross_remove_drops.contains(&(bb_idx, i)) {
                stats.drop_count = stats.drop_count.saturating_sub(1);
                continue;
            }
            if let Some((tok, static_unique)) = cross_alloc_rewrites.get(&(bb_idx, i))
                && let SsaInst::AllocCon {
                    dst,
                    type_name,
                    type_module,
                    tag,
                    ctor_name,
                    field_names,
                    fields,
                } = inst
            {
                new_insts.push(SsaInst::AllocConReuse {
                    dst,
                    token: *tok,
                    type_name,
                    type_module,
                    tag,
                    ctor_name,
                    field_names,
                    fields,
                    static_unique: *static_unique,
                });
            } else {
                new_insts.push(inst);
            }
            if let Some((tok, scrut, arity, su)) = cross_drop_reuse.get(&(bb_idx, i)) {
                new_insts.push(SsaInst::DropReuse {
                    dst: *tok,
                    src: *scrut,
                    arity: *arity,
                    static_unique: *su,
                });
            }
        }
        bb.insts = new_insts;
    }
}

fn insert_local_allocs(func: &mut SsaFunc, stats: &mut PerceusStats) {
    let mut escaping = BTreeSet::new();
    for bb in &func.blocks {
        for u in term_uses(&bb.term) {
            match &bb.term {
                SsaTerm::CondBr { cond, .. } if u == *cond => {}
                _ => {
                    escaping.insert(u);
                }
            }
        }
        for inst in &bb.insts {
            match inst {
                SsaInst::Call { args, .. }
                | SsaInst::AllocCon { fields: args, .. }
                | SsaInst::AllocConReuse { fields: args, .. }
                | SsaInst::AllocTuple { items: args, .. }
                | SsaInst::AllocList { items: args, .. } => {
                    escaping.extend(args);
                }
                SsaInst::CallClosure { callee, args, .. } => {
                    escaping.insert(*callee);
                    escaping.extend(args);
                }
                SsaInst::InitThunk { captures, .. } => {
                    escaping.extend(captures);
                }
                SsaInst::Prim { args, .. } => {
                    escaping.extend(args);
                }
                // The new record has the value and the fields of the old one.
                SsaInst::RecordSet { src, value, .. } => {
                    escaping.extend([*src, *value]);
                }
                SsaInst::RecordRest { src, .. } => {
                    escaping.insert(*src);
                }
                _ => {}
            }
        }
    }

    // Propagate through Copy.
    loop {
        let mut changed = false;
        for bb in &func.blocks {
            for inst in &bb.insts {
                if let SsaInst::Copy { dst, src } = inst
                    && escaping.contains(dst)
                    && escaping.insert(*src)
                {
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    for bb in &mut func.blocks {
        let old_insts = std::mem::take(&mut bb.insts);
        let mut new_insts = Vec::with_capacity(old_insts.len());
        for inst in old_insts {
            let local_dst = match &inst {
                SsaInst::AllocCon { dst, .. }
                | SsaInst::AllocTuple { dst, .. }
                | SsaInst::AllocList { dst, .. }
                    if !escaping.contains(dst) =>
                {
                    Some(*dst)
                }
                _ => None,
            };
            new_insts.push(inst);
            if let Some(reg) = local_dst {
                new_insts.push(SsaInst::AllocLocal { reg });
                stats.local_allocs += 1;
            }
        }
        bb.insts = new_insts;
    }
}
