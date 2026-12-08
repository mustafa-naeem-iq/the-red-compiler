use std::collections::{BTreeMap, BTreeSet};

use crate::hash::SlotId;
use crate::ir::{Inst, IrError, IrFunction, LabelId, VReg};
use crate::slab::CoatQuality;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptResult {
    pub func: IrFunction,
    pub inlined_deps: Vec<SlotId>,
}

fn inst_dst(inst: &Inst) -> Option<VReg> {
    match *inst {
        Inst::Param { dst, .. }
        | Inst::ConstI64 { dst, .. }
        | Inst::Mov { dst, .. }
        | Inst::Add { dst, .. }
        | Inst::Sub { dst, .. }
        | Inst::Mul { dst, .. }
        | Inst::BitAnd { dst, .. }
        | Inst::BitOr { dst, .. }
        | Inst::ShlImm { dst, .. }
        | Inst::SarImm { dst, .. }
        | Inst::CallHelper { dst, .. }
        | Inst::CallSlot { dst, .. } => Some(dst),
        _ => None,
    }
}

fn compute_def_counts(func: &IrFunction) -> Vec<u32> {
    let mut counts = vec![0u32; func.num_vregs as usize];
    for inst in &func.insts {
        if let Some(dst) = inst_dst(inst) {
            if let Some(c) = counts.get_mut(dst.0 as usize) {
                *c += 1;
            }
        }
    }
    counts
}

fn is_ssa(def_counts: &[u32], v: VReg) -> bool {
    def_counts.get(v.0 as usize).copied().unwrap_or(0) == 1
}

pub fn fold_constants_and_identities(func: &IrFunction) -> IrFunction {
    let def_counts = compute_def_counts(func);
    let mut consts: Vec<Option<i64>> = vec![None; func.num_vregs as usize];
    let mut out = Vec::with_capacity(func.insts.len());

    let get_const = |consts: &[Option<i64>], v: VReg| -> Option<i64> {
        if is_ssa(&def_counts, v) {
            consts.get(v.0 as usize).copied().flatten()
        } else {
            None
        }
    };

    for inst in &func.insts {
        match *inst {
            Inst::ConstI64 { dst, imm } => {
                if is_ssa(&def_counts, dst) {
                    consts[dst.0 as usize] = Some(imm);
                }
                out.push(*inst);
            }
            Inst::Mov { dst, src } => {
                if let Some(c) = get_const(&consts, src) {
                    if is_ssa(&def_counts, dst) {
                        consts[dst.0 as usize] = Some(c);
                    }
                    out.push(Inst::ConstI64 { dst, imm: c });
                } else {
                    out.push(*inst);
                }
            }
            Inst::Add { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a.wrapping_add(b);
                        if is_ssa(&def_counts, dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (Some(0), None) => out.push(Inst::Mov { dst, src: rhs }),
                    (None, Some(0)) => out.push(Inst::Mov { dst, src: lhs }),
                    _ => out.push(*inst),
                }
            }
            Inst::Sub { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a.wrapping_sub(b);
                        if is_ssa(&def_counts, dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (None, Some(0)) => out.push(Inst::Mov { dst, src: lhs }),
                    _ => out.push(*inst),
                }
            }
            Inst::Mul { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a.wrapping_mul(b);
                        if is_ssa(&def_counts, dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (Some(0), _) | (_, Some(0)) => {
                        if is_ssa(&def_counts, dst) {
                            consts[dst.0 as usize] = Some(0);
                        }
                        out.push(Inst::ConstI64 { dst, imm: 0 });
                    }
                    (Some(1), None) => out.push(Inst::Mov { dst, src: rhs }),
                    (None, Some(1)) => out.push(Inst::Mov { dst, src: lhs }),
                    _ => out.push(*inst),
                }
            }
            Inst::BitAnd { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a & b;
                        if is_ssa(&def_counts, dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (Some(0), _) | (_, Some(0)) => {
                        if is_ssa(&def_counts, dst) {
                            consts[dst.0 as usize] = Some(0);
                        }
                        out.push(Inst::ConstI64 { dst, imm: 0 });
                    }
                    (Some(-1), None) => out.push(Inst::Mov { dst, src: rhs }),
                    (None, Some(-1)) => out.push(Inst::Mov { dst, src: lhs }),
                    _ => out.push(*inst),
                }
            }
            Inst::BitOr { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a | b;
                        if is_ssa(&def_counts, dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (Some(0), None) => out.push(Inst::Mov { dst, src: rhs }),
                    (None, Some(0)) => out.push(Inst::Mov { dst, src: lhs }),
                    _ => out.push(*inst),
                }
            }
            Inst::ShlImm { dst, src, shift } => {
                if let Some(a) = get_const(&consts, src) {
                    let imm = a.wrapping_shl(shift as u32);
                    if is_ssa(&def_counts, dst) {
                        consts[dst.0 as usize] = Some(imm);
                    }
                    out.push(Inst::ConstI64 { dst, imm });
                } else if shift == 0 {
                    out.push(Inst::Mov { dst, src });
                } else {
                    out.push(*inst);
                }
            }
            Inst::SarImm { dst, src, shift } => {
                if let Some(a) = get_const(&consts, src) {
                    let imm = a.wrapping_shr(shift as u32);
                    if is_ssa(&def_counts, dst) {
                        consts[dst.0 as usize] = Some(imm);
                    }
                    out.push(Inst::ConstI64 { dst, imm });
                } else if shift == 0 {
                    out.push(Inst::Mov { dst, src });
                } else {
                    out.push(*inst);
                }
            }
            Inst::GuardTagEq {
                src,
                mask,
                expected,
            } => {
                if let Some(c) = get_const(&consts, src) {
                    if ((c as u64) & mask) == expected {
                        continue;
                    }
                }
                out.push(*inst);
            }
            Inst::GuardEq { lhs, rhs } => {
                if is_ssa(&def_counts, lhs) && is_ssa(&def_counts, rhs) {
                    if lhs == rhs {
                        continue;
                    }
                    if let (Some(a), Some(b)) = (get_const(&consts, lhs), get_const(&consts, rhs)) {
                        if a == b {
                            continue;
                        }
                    }
                }
                out.push(*inst);
            }
            Inst::GuardNotEq { lhs, rhs } => {
                if is_ssa(&def_counts, lhs) && is_ssa(&def_counts, rhs) {
                    if let (Some(a), Some(b)) = (get_const(&consts, lhs), get_const(&consts, rhs)) {
                        if a != b {
                            continue;
                        }
                    }
                }
                out.push(*inst);
            }
            Inst::BranchLt {
                lhs,
                rhs,
                if_true,
                if_false,
            } => {
                if let (Some(a), Some(b)) = (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    out.push(Inst::Jump {
                        target: if a < b { if_true } else { if_false },
                    });
                } else {
                    out.push(*inst);
                }
            }
            Inst::BranchEq {
                lhs,
                rhs,
                if_true,
                if_false,
            } => {
                if let (Some(a), Some(b)) = (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    out.push(Inst::Jump {
                        target: if a == b { if_true } else { if_false },
                    });
                } else {
                    out.push(*inst);
                }
            }
            _ => out.push(*inst),
        }
    }

    IrFunction {
        num_vregs: func.num_vregs,
        num_labels: func.num_labels,
        insts: out,
    }
}

fn resolve_alias(alias: &[VReg], mut v: VReg) -> VReg {
    for _ in 0..alias.len() {
        let next = alias[v.0 as usize];
        if next == v {
            return v;
        }
        v = next;
    }
    v
}

pub fn propagate_copies_and_dedup_guards(func: &IrFunction) -> IrFunction {
    let def_counts = compute_def_counts(func);
    let mut alias: Vec<VReg> = (0..func.num_vregs).map(VReg).collect();
    let mut entry_tag_guards: BTreeSet<(u16, u64, u64)> = BTreeSet::new();
    let mut block_tag_guards: BTreeSet<(u16, u64, u64)> = BTreeSet::new();
    let mut entry_eq_guards: BTreeSet<(u16, u16)> = BTreeSet::new();
    let mut block_eq_guards: BTreeSet<(u16, u16)> = BTreeSet::new();
    let mut entry_ne_guards: BTreeSet<(u16, u16)> = BTreeSet::new();
    let mut block_ne_guards: BTreeSet<(u16, u16)> = BTreeSet::new();
    let mut in_entry = true;
    let mut out = Vec::with_capacity(func.insts.len());

    for inst in &func.insts {
        match *inst {
            Inst::Mov { dst, src } => {
                let r_src = resolve_alias(&alias, src);
                if dst == r_src {
                    continue;
                }
                if is_ssa(&def_counts, dst) && is_ssa(&def_counts, r_src) {
                    alias[dst.0 as usize] = r_src;
                }
                out.push(Inst::Mov { dst, src: r_src });
            }
            Inst::Add { dst, lhs, rhs } => out.push(Inst::Add {
                dst,
                lhs: resolve_alias(&alias, lhs),
                rhs: resolve_alias(&alias, rhs),
            }),
            Inst::Sub { dst, lhs, rhs } => out.push(Inst::Sub {
                dst,
                lhs: resolve_alias(&alias, lhs),
                rhs: resolve_alias(&alias, rhs),
            }),
            Inst::Mul { dst, lhs, rhs } => out.push(Inst::Mul {
                dst,
                lhs: resolve_alias(&alias, lhs),
                rhs: resolve_alias(&alias, rhs),
            }),
            Inst::BitAnd { dst, lhs, rhs } => out.push(Inst::BitAnd {
                dst,
                lhs: resolve_alias(&alias, lhs),
                rhs: resolve_alias(&alias, rhs),
            }),
            Inst::BitOr { dst, lhs, rhs } => out.push(Inst::BitOr {
                dst,
                lhs: resolve_alias(&alias, lhs),
                rhs: resolve_alias(&alias, rhs),
            }),
            Inst::ShlImm { dst, src, shift } => out.push(Inst::ShlImm {
                dst,
                src: resolve_alias(&alias, src),
                shift,
            }),
            Inst::SarImm { dst, src, shift } => out.push(Inst::SarImm {
                dst,
                src: resolve_alias(&alias, src),
                shift,
            }),
            Inst::GuardTagEq {
                src,
                mask,
                expected,
            } => {
                let r_src = resolve_alias(&alias, src);
                let g = (r_src.0, mask, expected);
                if is_ssa(&def_counts, r_src) {
                    if entry_tag_guards.contains(&g) || block_tag_guards.contains(&g) {
                        continue;
                    }
                    if in_entry {
                        entry_tag_guards.insert(g);
                    } else {
                        block_tag_guards.insert(g);
                    }
                }
                out.push(Inst::GuardTagEq {
                    src: r_src,
                    mask,
                    expected,
                });
            }
            Inst::GuardEq { lhs, rhs } => {
                let r_lhs = resolve_alias(&alias, lhs);
                let r_rhs = resolve_alias(&alias, rhs);
                if is_ssa(&def_counts, r_lhs) && is_ssa(&def_counts, r_rhs) {
                    if r_lhs == r_rhs {
                        continue;
                    }
                    let key = (r_lhs.0.min(r_rhs.0), r_lhs.0.max(r_rhs.0));
                    if entry_eq_guards.contains(&key) || block_eq_guards.contains(&key) {
                        continue;
                    }
                    if in_entry {
                        entry_eq_guards.insert(key);
                    } else {
                        block_eq_guards.insert(key);
                    }
                }
                out.push(Inst::GuardEq {
                    lhs: r_lhs,
                    rhs: r_rhs,
                });
            }
            Inst::GuardNotEq { lhs, rhs } => {
                let r_lhs = resolve_alias(&alias, lhs);
                let r_rhs = resolve_alias(&alias, rhs);
                if is_ssa(&def_counts, r_lhs) && is_ssa(&def_counts, r_rhs) {
                    let key = (r_lhs.0.min(r_rhs.0), r_lhs.0.max(r_rhs.0));
                    if entry_ne_guards.contains(&key) || block_ne_guards.contains(&key) {
                        continue;
                    }
                    if in_entry {
                        entry_ne_guards.insert(key);
                    } else {
                        block_ne_guards.insert(key);
                    }
                }
                out.push(Inst::GuardNotEq {
                    lhs: r_lhs,
                    rhs: r_rhs,
                });
            }
            Inst::Label(_) | Inst::Jump { .. } => {
                in_entry = false;
                block_tag_guards.clear();
                block_eq_guards.clear();
                block_ne_guards.clear();
                out.push(*inst);
            }
            Inst::BranchLt {
                lhs,
                rhs,
                if_true,
                if_false,
            } => {
                in_entry = false;
                block_tag_guards.clear();
                block_eq_guards.clear();
                block_ne_guards.clear();
                out.push(Inst::BranchLt {
                    lhs: resolve_alias(&alias, lhs),
                    rhs: resolve_alias(&alias, rhs),
                    if_true,
                    if_false,
                });
            }
            Inst::BranchEq {
                lhs,
                rhs,
                if_true,
                if_false,
            } => {
                in_entry = false;
                block_tag_guards.clear();
                block_eq_guards.clear();
                block_ne_guards.clear();
                out.push(Inst::BranchEq {
                    lhs: resolve_alias(&alias, lhs),
                    rhs: resolve_alias(&alias, rhs),
                    if_true,
                    if_false,
                });
            }
            Inst::CallHelper {
                dst,
                helper_idx,
                arg0,
                arg1,
            } => out.push(Inst::CallHelper {
                dst,
                helper_idx,
                arg0: resolve_alias(&alias, arg0),
                arg1: resolve_alias(&alias, arg1),
            }),
            Inst::CallSlot {
                dst,
                slot_id,
                arg0,
                arg1,
            } => out.push(Inst::CallSlot {
                dst,
                slot_id,
                arg0: resolve_alias(&alias, arg0),
                arg1: resolve_alias(&alias, arg1),
            }),
            Inst::Ret { src } => out.push(Inst::Ret {
                src: resolve_alias(&alias, src),
            }),
            Inst::Param { .. } | Inst::ConstI64 { .. } => out.push(*inst),
        }
    }

    IrFunction {
        num_vregs: func.num_vregs,
        num_labels: func.num_labels,
        insts: out,
    }
}

fn jump_targets(inst: &Inst) -> [Option<LabelId>; 2] {
    match *inst {
        Inst::Jump { target } => [Some(target), None],
        Inst::BranchLt {
            if_true, if_false, ..
        }
        | Inst::BranchEq {
            if_true, if_false, ..
        } => [Some(if_true), Some(if_false)],
        _ => [None, None],
    }
}

pub fn hoist_loop_invariants(func: &IrFunction) -> IrFunction {
    let def_counts = compute_def_counts(func);
    let mut label_positions = vec![None; func.num_labels as usize];
    for (idx, inst) in func.insts.iter().enumerate() {
        if let Inst::Label(l) = *inst {
            if let Some(slot) = label_positions.get_mut(l.0 as usize) {
                *slot = Some(idx);
            }
        }
    }

    let mut loops: Vec<(usize, usize)> = Vec::new();
    for (idx, inst) in func.insts.iter().enumerate() {
        for tgt in jump_targets(inst).into_iter().flatten() {
            if let Some(Some(lpos)) = label_positions.get(tgt.0 as usize) {
                if *lpos < idx {
                    loops.push((*lpos, idx));
                }
            }
        }
    }
    if loops.is_empty() {
        return func.clone();
    }

    // Merge overlapping loops with the same header by keeping the furthest backedge,
    // and process non-overlapping loops sequentially.
    loops.sort_by_key(|&(s, e)| (s, std::cmp::Reverse(e)));
    let mut selected: Vec<(usize, usize)> = Vec::new();
    let mut covered_until = 0usize;
    for (s, e) in loops {
        if s >= covered_until {
            selected.push((s, e));
            covered_until = e + 1;
        }
    }

    let mut out = Vec::with_capacity(func.insts.len());
    let mut cursor = 0usize;
    let mut available: BTreeSet<u16> = BTreeSet::new();

    for (lpos, bpos) in selected {
        let preheader_jump = lpos > cursor
            && lpos > 0
            && matches!(
                func.insts[lpos - 1],
                Inst::Jump { target }
                    if label_positions
                        .get(target.0 as usize)
                        .copied()
                        .flatten()
                        .is_some_and(|tpos| tpos >= lpos && tpos <= bpos)
            );
        let emit_before = if preheader_jump { lpos - 1 } else { lpos };

        while cursor < emit_before {
            let inst = func.insts[cursor];
            if let Some(dst) = inst_dst(&inst) {
                if is_ssa(&def_counts, dst) {
                    available.insert(dst.0);
                }
            }
            out.push(inst);
            cursor += 1;
        }

        let mut hoisted = Vec::new();
        let mut body = Vec::new();
        let mut seen_call_in_loop = false;

        for idx in lpos..=bpos {
            let inst = func.insts[idx];
            match inst {
                Inst::CallHelper { .. } | Inst::CallSlot { .. } => {
                    seen_call_in_loop = true;
                    body.push(inst);
                }
                Inst::ConstI64 { dst, .. } if is_ssa(&def_counts, dst) => {
                    available.insert(dst.0);
                    hoisted.push(inst);
                }
                Inst::Mov { dst, src }
                    if is_ssa(&def_counts, dst) && available.contains(&src.0) =>
                {
                    available.insert(dst.0);
                    hoisted.push(inst);
                }
                Inst::Add { dst, lhs, rhs }
                | Inst::Sub { dst, lhs, rhs }
                | Inst::Mul { dst, lhs, rhs }
                | Inst::BitAnd { dst, lhs, rhs }
                | Inst::BitOr { dst, lhs, rhs }
                    if is_ssa(&def_counts, dst)
                        && available.contains(&lhs.0)
                        && available.contains(&rhs.0) =>
                {
                    available.insert(dst.0);
                    hoisted.push(inst);
                }
                Inst::ShlImm { dst, src, .. } | Inst::SarImm { dst, src, .. }
                    if is_ssa(&def_counts, dst) && available.contains(&src.0) =>
                {
                    available.insert(dst.0);
                    hoisted.push(inst);
                }
                Inst::GuardTagEq { src, .. }
                    if !seen_call_in_loop && available.contains(&src.0) =>
                {
                    hoisted.push(inst);
                }
                Inst::GuardEq { lhs, rhs } | Inst::GuardNotEq { lhs, rhs }
                    if !seen_call_in_loop
                        && available.contains(&lhs.0)
                        && available.contains(&rhs.0) =>
                {
                    hoisted.push(inst);
                }
                _ => body.push(inst),
            }
        }

        out.extend(hoisted);
        if preheader_jump {
            out.push(func.insts[lpos - 1]);
        }
        out.extend(body);
        cursor = bpos + 1;
    }

    while cursor < func.insts.len() {
        out.push(func.insts[cursor]);
        cursor += 1;
    }

    IrFunction {
        num_vregs: func.num_vregs,
        num_labels: func.num_labels,
        insts: out,
    }
}

fn is_pure_def(inst: &Inst) -> Option<VReg> {
    match *inst {
        Inst::Param { dst, .. }
        | Inst::ConstI64 { dst, .. }
        | Inst::Mov { dst, .. }
        | Inst::Add { dst, .. }
        | Inst::Sub { dst, .. }
        | Inst::Mul { dst, .. }
        | Inst::BitAnd { dst, .. }
        | Inst::BitOr { dst, .. }
        | Inst::ShlImm { dst, .. }
        | Inst::SarImm { dst, .. } => Some(dst),
        _ => None,
    }
}

pub fn eliminate_dead_code(func: &IrFunction) -> IrFunction {
    let mut insts = func.insts.clone();

    loop {
        let mut uses = vec![0u32; func.num_vregs as usize];
        let mut label_refs = vec![0u32; func.num_labels as usize];

        let mut mark_use = |v: VReg| {
            if let Some(u) = uses.get_mut(v.0 as usize) {
                *u += 1;
            }
        };

        for inst in &insts {
            match *inst {
                Inst::Mov { src, .. }
                | Inst::ShlImm { src, .. }
                | Inst::SarImm { src, .. }
                | Inst::GuardTagEq { src, .. }
                | Inst::Ret { src } => mark_use(src),
                Inst::Add { lhs, rhs, .. }
                | Inst::Sub { lhs, rhs, .. }
                | Inst::Mul { lhs, rhs, .. }
                | Inst::BitAnd { lhs, rhs, .. }
                | Inst::BitOr { lhs, rhs, .. }
                | Inst::GuardEq { lhs, rhs }
                | Inst::GuardNotEq { lhs, rhs } => {
                    mark_use(lhs);
                    mark_use(rhs);
                }
                Inst::BranchLt {
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                }
                | Inst::BranchEq {
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    mark_use(lhs);
                    mark_use(rhs);
                    if let Some(r) = label_refs.get_mut(if_true.0 as usize) {
                        *r += 1;
                    }
                    if let Some(r) = label_refs.get_mut(if_false.0 as usize) {
                        *r += 1;
                    }
                }
                Inst::Jump { target } => {
                    if let Some(r) = label_refs.get_mut(target.0 as usize) {
                        *r += 1;
                    }
                }
                Inst::CallHelper { arg0, arg1, .. } | Inst::CallSlot { arg0, arg1, .. } => {
                    mark_use(arg0);
                    mark_use(arg1);
                }
                Inst::Param { .. } | Inst::ConstI64 { .. } | Inst::Label(_) => {}
            }
        }

        let before = insts.len();
        insts.retain(|inst| {
            if let Some(dst) = is_pure_def(inst) {
                return uses.get(dst.0 as usize).copied().unwrap_or(0) > 0;
            }
            if let Inst::Label(l) = *inst {
                return label_refs.get(l.0 as usize).copied().unwrap_or(0) > 0;
            }
            true
        });

        if insts.len() == before {
            break;
        }
    }

    IrFunction {
        num_vregs: func.num_vregs,
        num_labels: func.num_labels,
        insts,
    }
}

fn callee_has_guards(callee: &IrFunction) -> bool {
    callee.insts.iter().any(|i| {
        matches!(
            i,
            Inst::GuardTagEq { .. } | Inst::GuardEq { .. } | Inst::GuardNotEq { .. }
        )
    })
}

fn callee_has_calls(callee: &IrFunction) -> bool {
    callee
        .insts
        .iter()
        .any(|i| matches!(i, Inst::CallHelper { .. } | Inst::CallSlot { .. }))
}

pub fn inline_callees(
    self_slot: SlotId,
    func: &IrFunction,
    known_ir: &BTreeMap<SlotId, IrFunction>,
) -> (IrFunction, Vec<SlotId>) {
    let mut next_vreg = func.num_vregs;
    let mut next_label = func.num_labels;
    let mut out = Vec::with_capacity(func.insts.len());
    let mut inlined_set = BTreeSet::new();
    let mut seen_side_effect = false;

    for inst in &func.insts {
        match *inst {
            Inst::CallHelper { .. } => {
                seen_side_effect = true;
                out.push(*inst);
            }
            Inst::CallSlot {
                dst,
                slot_id,
                arg0,
                arg1,
            } => {
                let candidate = if slot_id != self_slot {
                    known_ir.get(&slot_id).filter(|callee| {
                        if seen_side_effect && callee_has_guards(callee) {
                            return false;
                        }
                        let Some(new_vregs) = next_vreg.checked_add(callee.num_vregs) else {
                            return false;
                        };
                        let Some(_) = next_label.checked_add(callee.num_labels.saturating_add(1))
                        else {
                            return false;
                        };
                        let frame = ((3 + new_vregs as usize) * 8 + 15) & !15;
                        frame <= 4080
                    })
                } else {
                    None
                };

                if let Some(callee) = candidate {
                    let v_off = next_vreg;
                    let l_off = next_label;
                    let end_label = LabelId(l_off + callee.num_labels);
                    next_vreg += callee.num_vregs;
                    next_label += callee.num_labels + 1;

                    let rv = |v: VReg| VReg(v.0 + v_off);
                    let rl = |l: LabelId| LabelId(l.0 + l_off);

                    for cinst in &callee.insts {
                        match *cinst {
                            Inst::Param { dst: cdst, index } => out.push(Inst::Mov {
                                dst: rv(cdst),
                                src: if index == 0 { arg0 } else { arg1 },
                            }),
                            Inst::ConstI64 { dst: cdst, imm } => {
                                out.push(Inst::ConstI64 { dst: rv(cdst), imm })
                            }
                            Inst::Mov { dst: cdst, src } => out.push(Inst::Mov {
                                dst: rv(cdst),
                                src: rv(src),
                            }),
                            Inst::Add {
                                dst: cdst,
                                lhs,
                                rhs,
                            } => out.push(Inst::Add {
                                dst: rv(cdst),
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                            }),
                            Inst::Sub {
                                dst: cdst,
                                lhs,
                                rhs,
                            } => out.push(Inst::Sub {
                                dst: rv(cdst),
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                            }),
                            Inst::Mul {
                                dst: cdst,
                                lhs,
                                rhs,
                            } => out.push(Inst::Mul {
                                dst: rv(cdst),
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                            }),
                            Inst::BitAnd {
                                dst: cdst,
                                lhs,
                                rhs,
                            } => out.push(Inst::BitAnd {
                                dst: rv(cdst),
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                            }),
                            Inst::BitOr {
                                dst: cdst,
                                lhs,
                                rhs,
                            } => out.push(Inst::BitOr {
                                dst: rv(cdst),
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                            }),
                            Inst::ShlImm {
                                dst: cdst,
                                src,
                                shift,
                            } => out.push(Inst::ShlImm {
                                dst: rv(cdst),
                                src: rv(src),
                                shift,
                            }),
                            Inst::SarImm {
                                dst: cdst,
                                src,
                                shift,
                            } => out.push(Inst::SarImm {
                                dst: rv(cdst),
                                src: rv(src),
                                shift,
                            }),
                            Inst::GuardTagEq {
                                src,
                                mask,
                                expected,
                            } => out.push(Inst::GuardTagEq {
                                src: rv(src),
                                mask,
                                expected,
                            }),
                            Inst::GuardEq { lhs, rhs } => out.push(Inst::GuardEq {
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                            }),
                            Inst::GuardNotEq { lhs, rhs } => out.push(Inst::GuardNotEq {
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                            }),
                            Inst::Label(l) => out.push(Inst::Label(rl(l))),
                            Inst::Jump { target } => out.push(Inst::Jump { target: rl(target) }),
                            Inst::BranchLt {
                                lhs,
                                rhs,
                                if_true,
                                if_false,
                            } => out.push(Inst::BranchLt {
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                                if_true: rl(if_true),
                                if_false: rl(if_false),
                            }),
                            Inst::BranchEq {
                                lhs,
                                rhs,
                                if_true,
                                if_false,
                            } => out.push(Inst::BranchEq {
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                                if_true: rl(if_true),
                                if_false: rl(if_false),
                            }),
                            Inst::CallHelper {
                                dst: cdst,
                                helper_idx,
                                arg0: ca0,
                                arg1: ca1,
                            } => out.push(Inst::CallHelper {
                                dst: rv(cdst),
                                helper_idx,
                                arg0: rv(ca0),
                                arg1: rv(ca1),
                            }),
                            Inst::CallSlot {
                                dst: cdst,
                                slot_id: cslot,
                                arg0: ca0,
                                arg1: ca1,
                            } => out.push(Inst::CallSlot {
                                dst: rv(cdst),
                                slot_id: cslot,
                                arg0: rv(ca0),
                                arg1: rv(ca1),
                            }),
                            Inst::Ret { src } => {
                                out.push(Inst::Mov { dst, src: rv(src) });
                                out.push(Inst::Jump { target: end_label });
                            }
                        }
                    }

                    out.push(Inst::Label(end_label));
                    inlined_set.insert(slot_id);
                    if callee_has_calls(callee) {
                        seen_side_effect = true;
                    }
                } else {
                    seen_side_effect = true;
                    out.push(*inst);
                }
            }
            _ => out.push(*inst),
        }
    }

    (
        IrFunction {
            num_vregs: next_vreg,
            num_labels: next_label,
            insts: out,
        },
        inlined_set.into_iter().collect(),
    )
}

pub fn optimize_for_coat(
    self_slot: SlotId,
    func: &IrFunction,
    quality: CoatQuality,
    known_ir: &BTreeMap<SlotId, IrFunction>,
) -> Result<OptResult, IrError> {
    func.validate()?;

    match quality {
        CoatQuality::Dry | CoatQuality::Primer => Ok(OptResult {
            func: func.clone(),
            inlined_deps: Vec::new(),
        }),
        CoatQuality::Polished => {
            let mut cur = func.clone();
            for _ in 0..2 {
                cur = fold_constants_and_identities(&cur);
                cur = propagate_copies_and_dedup_guards(&cur);
                cur = eliminate_dead_code(&cur);
            }
            cur.validate()?;
            Ok(OptResult {
                func: cur,
                inlined_deps: Vec::new(),
            })
        }
        CoatQuality::Sealed => {
            let (inlined, inlined_deps) = inline_callees(self_slot, func, known_ir);
            let mut cur = hoist_loop_invariants(&inlined);
            for _ in 0..3 {
                cur = fold_constants_and_identities(&cur);
                cur = propagate_copies_and_dedup_guards(&cur);
                cur = eliminate_dead_code(&cur);
            }
            cur.validate()?;
            Ok(OptResult {
                func: cur,
                inlined_deps,
            })
        }
    }
}
