use std::collections::{BTreeMap, BTreeSet};

use crate::hash::SlotId;
use crate::ir::{Inst, IrError, IrFunction, LabelId, SelectCond, VReg};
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
        | Inst::Div { dst, .. }
        | Inst::Mod { dst, .. }
        | Inst::BitAnd { dst, .. }
        | Inst::BitOr { dst, .. }
        | Inst::ShlImm { dst, .. }
        | Inst::SarImm { dst, .. }
        | Inst::CallHelper { dst, .. }
        | Inst::CallSlot { dst, .. }
        | Inst::Select { dst, .. } => Some(dst),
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

fn eval_select_cond(cond: SelectCond, a: i64, b: i64) -> bool {
    match cond {
        SelectCond::Eq => a == b,
        SelectCond::Ne => a != b,
        SelectCond::Lt => a < b,
        SelectCond::Ult => (a as u64) < (b as u64),
    }
}

pub fn fold_constants_and_identities(func: &IrFunction) -> IrFunction {
    let def_counts = compute_def_counts(func);
    let mut consts: Vec<Option<i64>> = vec![None; func.num_vregs as usize];
    #[allow(clippy::type_complexity)]
    let mut select_arms: Vec<Option<(SelectCond, VReg, VReg, u32, u32, i64, i64)>> =
        vec![None; func.num_vregs as usize];
    let mut versions: Vec<u32> = vec![0; func.num_vregs as usize];
    let mut next_vreg = func.num_vregs;
    let mut out = Vec::with_capacity(func.insts.len());

    let is_ssa_or_fresh =
        |v: VReg| -> bool { (v.0 as usize) >= func.num_vregs as usize || is_ssa(&def_counts, v) };

    let get_const = |consts: &[Option<i64>], v: VReg| -> Option<i64> {
        if is_ssa_or_fresh(v) {
            consts.get(v.0 as usize).copied().flatten()
        } else {
            None
        }
    };

    let alloc_const =
        |next_vreg: &mut u16,
         consts: &mut Vec<Option<i64>>,
         select_arms: &mut Vec<Option<(SelectCond, VReg, VReg, u32, u32, i64, i64)>>,
         versions: &mut Vec<u32>,
         out: &mut Vec<Inst>,
         imm: i64|
         -> VReg {
            let v = VReg(*next_vreg);
            *next_vreg += 1;
            consts.push(Some(imm));
            select_arms.push(None);
            versions.push(0);
            out.push(Inst::ConstI64 { dst: v, imm });
            v
        };

    for inst in &func.insts {
        if let Some(dst) = inst_dst(inst) {
            let idx = dst.0 as usize;
            if idx < versions.len() {
                versions[idx] = versions[idx].wrapping_add(1);
            }
        }
        match *inst {
            Inst::ConstI64 { dst, imm } => {
                if is_ssa_or_fresh(dst) {
                    consts[dst.0 as usize] = Some(imm);
                }
                out.push(*inst);
            }
            Inst::Mov { dst, src } => {
                if let Some(c) = get_const(&consts, src) {
                    if is_ssa_or_fresh(dst) {
                        consts[dst.0 as usize] = Some(c);
                    }
                    out.push(Inst::ConstI64 { dst, imm: c });
                } else {
                    if is_ssa_or_fresh(dst) && is_ssa_or_fresh(src) {
                        select_arms[dst.0 as usize] = select_arms[src.0 as usize];
                    }
                    out.push(*inst);
                }
            }
            Inst::Add { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a.wrapping_add(b);
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (Some(0), None) => {
                        if is_ssa_or_fresh(dst) && is_ssa_or_fresh(rhs) {
                            select_arms[dst.0 as usize] = select_arms[rhs.0 as usize];
                        }
                        out.push(Inst::Mov { dst, src: rhs });
                    }
                    (None, Some(0)) => {
                        if is_ssa_or_fresh(dst) && is_ssa_or_fresh(lhs) {
                            select_arms[dst.0 as usize] = select_arms[lhs.0 as usize];
                        }
                        out.push(Inst::Mov { dst, src: lhs });
                    }
                    (None, Some(c)) if is_ssa_or_fresh(dst) && is_ssa_or_fresh(lhs) => {
                        if let Some((pcond, a, b, va, vb, kt, kf)) = select_arms[lhs.0 as usize] {
                            if versions[a.0 as usize] == va && versions[b.0 as usize] == vb {
                                let nt = kt.wrapping_add(c);
                                let nf = kf.wrapping_add(c);
                                if nt == nf {
                                    consts[dst.0 as usize] = Some(nt);
                                    out.push(Inst::ConstI64 { dst, imm: nt });
                                } else {
                                    let vt = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nt,
                                    );
                                    let vf = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nf,
                                    );
                                    select_arms[dst.0 as usize] =
                                        Some((pcond, a, b, va, vb, nt, nf));
                                    out.push(Inst::Select {
                                        dst,
                                        cond: pcond,
                                        lhs: a,
                                        rhs: b,
                                        if_true: vt,
                                        if_false: vf,
                                    });
                                }
                                continue;
                            }
                        }
                        out.push(*inst);
                    }
                    (Some(c), None) if is_ssa_or_fresh(dst) && is_ssa_or_fresh(rhs) => {
                        if let Some((pcond, a, b, va, vb, kt, kf)) = select_arms[rhs.0 as usize] {
                            if versions[a.0 as usize] == va && versions[b.0 as usize] == vb {
                                let nt = kt.wrapping_add(c);
                                let nf = kf.wrapping_add(c);
                                if nt == nf {
                                    consts[dst.0 as usize] = Some(nt);
                                    out.push(Inst::ConstI64 { dst, imm: nt });
                                } else {
                                    let vt = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nt,
                                    );
                                    let vf = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nf,
                                    );
                                    select_arms[dst.0 as usize] =
                                        Some((pcond, a, b, va, vb, nt, nf));
                                    out.push(Inst::Select {
                                        dst,
                                        cond: pcond,
                                        lhs: a,
                                        rhs: b,
                                        if_true: vt,
                                        if_false: vf,
                                    });
                                }
                                continue;
                            }
                        }
                        out.push(*inst);
                    }
                    _ => out.push(*inst),
                }
            }
            Inst::Sub { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a.wrapping_sub(b);
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (None, Some(0)) => {
                        if is_ssa_or_fresh(dst) && is_ssa_or_fresh(lhs) {
                            select_arms[dst.0 as usize] = select_arms[lhs.0 as usize];
                        }
                        out.push(Inst::Mov { dst, src: lhs });
                    }
                    _ => out.push(*inst),
                }
            }
            Inst::Mul { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a.wrapping_mul(b);
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (Some(0), _) | (_, Some(0)) => {
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(0);
                        }
                        out.push(Inst::ConstI64 { dst, imm: 0 });
                    }
                    (Some(1), None) => out.push(Inst::Mov { dst, src: rhs }),
                    (None, Some(1)) => out.push(Inst::Mov { dst, src: lhs }),
                    _ => out.push(*inst),
                }
            }
            Inst::Div { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) if b != 0 && !(a == i64::MIN && b == -1) => {
                        let imm = a.wrapping_div(b);
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (None, Some(1)) => out.push(Inst::Mov { dst, src: lhs }),
                    _ => out.push(*inst),
                }
            }
            Inst::Mod { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) if b != 0 && !(a == i64::MIN && b == -1) => {
                        let imm = a.wrapping_rem(b);
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    _ => out.push(*inst),
                }
            }
            Inst::BitAnd { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a & b;
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (Some(0), _) | (_, Some(0)) => {
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(0);
                        }
                        out.push(Inst::ConstI64 { dst, imm: 0 });
                    }
                    (Some(-1), None) => {
                        if is_ssa_or_fresh(dst) && is_ssa_or_fresh(rhs) {
                            select_arms[dst.0 as usize] = select_arms[rhs.0 as usize];
                        }
                        out.push(Inst::Mov { dst, src: rhs });
                    }
                    (None, Some(-1)) => {
                        if is_ssa_or_fresh(dst) && is_ssa_or_fresh(lhs) {
                            select_arms[dst.0 as usize] = select_arms[lhs.0 as usize];
                        }
                        out.push(Inst::Mov { dst, src: lhs });
                    }
                    (None, Some(m)) if is_ssa_or_fresh(dst) && is_ssa_or_fresh(lhs) => {
                        if let Some((pcond, a, b, va, vb, kt, kf)) = select_arms[lhs.0 as usize] {
                            if versions[a.0 as usize] == va && versions[b.0 as usize] == vb {
                                let nt = kt & m;
                                let nf = kf & m;
                                if nt == nf {
                                    consts[dst.0 as usize] = Some(nt);
                                    out.push(Inst::ConstI64 { dst, imm: nt });
                                } else {
                                    let vt = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nt,
                                    );
                                    let vf = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nf,
                                    );
                                    select_arms[dst.0 as usize] =
                                        Some((pcond, a, b, va, vb, nt, nf));
                                    out.push(Inst::Select {
                                        dst,
                                        cond: pcond,
                                        lhs: a,
                                        rhs: b,
                                        if_true: vt,
                                        if_false: vf,
                                    });
                                }
                                continue;
                            }
                        }
                        out.push(*inst);
                    }
                    (Some(m), None) if is_ssa_or_fresh(dst) && is_ssa_or_fresh(rhs) => {
                        if let Some((pcond, a, b, va, vb, kt, kf)) = select_arms[rhs.0 as usize] {
                            if versions[a.0 as usize] == va && versions[b.0 as usize] == vb {
                                let nt = kt & m;
                                let nf = kf & m;
                                if nt == nf {
                                    consts[dst.0 as usize] = Some(nt);
                                    out.push(Inst::ConstI64 { dst, imm: nt });
                                } else {
                                    let vt = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nt,
                                    );
                                    let vf = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nf,
                                    );
                                    select_arms[dst.0 as usize] =
                                        Some((pcond, a, b, va, vb, nt, nf));
                                    out.push(Inst::Select {
                                        dst,
                                        cond: pcond,
                                        lhs: a,
                                        rhs: b,
                                        if_true: vt,
                                        if_false: vf,
                                    });
                                }
                                continue;
                            }
                        }
                        out.push(*inst);
                    }
                    _ => out.push(*inst),
                }
            }
            Inst::BitOr { dst, lhs, rhs } => {
                match (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    (Some(a), Some(b)) => {
                        let imm = a | b;
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(imm);
                        }
                        out.push(Inst::ConstI64 { dst, imm });
                    }
                    (Some(0), None) => {
                        if is_ssa_or_fresh(dst) && is_ssa_or_fresh(rhs) {
                            select_arms[dst.0 as usize] = select_arms[rhs.0 as usize];
                        }
                        out.push(Inst::Mov { dst, src: rhs });
                    }
                    (None, Some(0)) => {
                        if is_ssa_or_fresh(dst) && is_ssa_or_fresh(lhs) {
                            select_arms[dst.0 as usize] = select_arms[lhs.0 as usize];
                        }
                        out.push(Inst::Mov { dst, src: lhs });
                    }
                    (None, Some(m)) if is_ssa_or_fresh(dst) && is_ssa_or_fresh(lhs) => {
                        if let Some((pcond, a, b, va, vb, kt, kf)) = select_arms[lhs.0 as usize] {
                            if versions[a.0 as usize] == va && versions[b.0 as usize] == vb {
                                let nt = kt | m;
                                let nf = kf | m;
                                if nt == nf {
                                    consts[dst.0 as usize] = Some(nt);
                                    out.push(Inst::ConstI64 { dst, imm: nt });
                                } else {
                                    let vt = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nt,
                                    );
                                    let vf = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nf,
                                    );
                                    select_arms[dst.0 as usize] =
                                        Some((pcond, a, b, va, vb, nt, nf));
                                    out.push(Inst::Select {
                                        dst,
                                        cond: pcond,
                                        lhs: a,
                                        rhs: b,
                                        if_true: vt,
                                        if_false: vf,
                                    });
                                }
                                continue;
                            }
                        }
                        out.push(*inst);
                    }
                    (Some(m), None) if is_ssa_or_fresh(dst) && is_ssa_or_fresh(rhs) => {
                        if let Some((pcond, a, b, va, vb, kt, kf)) = select_arms[rhs.0 as usize] {
                            if versions[a.0 as usize] == va && versions[b.0 as usize] == vb {
                                let nt = kt | m;
                                let nf = kf | m;
                                if nt == nf {
                                    consts[dst.0 as usize] = Some(nt);
                                    out.push(Inst::ConstI64 { dst, imm: nt });
                                } else {
                                    let vt = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nt,
                                    );
                                    let vf = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nf,
                                    );
                                    select_arms[dst.0 as usize] =
                                        Some((pcond, a, b, va, vb, nt, nf));
                                    out.push(Inst::Select {
                                        dst,
                                        cond: pcond,
                                        lhs: a,
                                        rhs: b,
                                        if_true: vt,
                                        if_false: vf,
                                    });
                                }
                                continue;
                            }
                        }
                        out.push(*inst);
                    }
                    (None, None)
                        if is_ssa_or_fresh(dst) && is_ssa_or_fresh(lhs) && is_ssa_or_fresh(rhs) =>
                    {
                        if let (
                            Some((c1, a1, b1, va1, vb1, kt1, kf1)),
                            Some((c2, a2, b2, va2, vb2, kt2, kf2)),
                        ) = (select_arms[lhs.0 as usize], select_arms[rhs.0 as usize])
                        {
                            if c1 == c2
                                && a1 == a2
                                && b1 == b2
                                && va1 == va2
                                && vb1 == vb2
                                && versions[a1.0 as usize] == va1
                                && versions[b1.0 as usize] == vb1
                            {
                                let nt = kt1 | kt2;
                                let nf = kf1 | kf2;
                                if nt == nf {
                                    consts[dst.0 as usize] = Some(nt);
                                    out.push(Inst::ConstI64 { dst, imm: nt });
                                } else {
                                    let vt = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nt,
                                    );
                                    let vf = alloc_const(
                                        &mut next_vreg,
                                        &mut consts,
                                        &mut select_arms,
                                        &mut versions,
                                        &mut out,
                                        nf,
                                    );
                                    select_arms[dst.0 as usize] =
                                        Some((c1, a1, b1, va1, vb1, nt, nf));
                                    out.push(Inst::Select {
                                        dst,
                                        cond: c1,
                                        lhs: a1,
                                        rhs: b1,
                                        if_true: vt,
                                        if_false: vf,
                                    });
                                }
                                continue;
                            }
                        }
                        out.push(*inst);
                    }
                    _ => out.push(*inst),
                }
            }
            Inst::Select {
                dst,
                cond,
                lhs,
                rhs,
                if_true,
                if_false,
            } => {
                if if_true == if_false {
                    if let Some(c) = get_const(&consts, if_true) {
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(c);
                        }
                        out.push(Inst::ConstI64 { dst, imm: c });
                    } else {
                        out.push(Inst::Mov { dst, src: if_true });
                    }
                    continue;
                }
                if let (Some(kl), Some(kr)) = (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    let chosen = if eval_select_cond(cond, kl, kr) {
                        if_true
                    } else {
                        if_false
                    };
                    if let Some(c) = get_const(&consts, chosen) {
                        if is_ssa_or_fresh(dst) {
                            consts[dst.0 as usize] = Some(c);
                        }
                        out.push(Inst::ConstI64 { dst, imm: c });
                    } else {
                        out.push(Inst::Mov { dst, src: chosen });
                    }
                    continue;
                }
                if is_ssa_or_fresh(lhs) {
                    if let (Some((pcond, a, b, va, vb, kt, kf)), Some(c)) =
                        (select_arms[lhs.0 as usize], get_const(&consts, rhs))
                    {
                        if versions[a.0 as usize] == va && versions[b.0 as usize] == vb {
                            let t_hit = eval_select_cond(cond, kt, c);
                            let f_hit = eval_select_cond(cond, kf, c);
                            if t_hit == f_hit {
                                let chosen = if t_hit { if_true } else { if_false };
                                if let Some(kv) = get_const(&consts, chosen) {
                                    if is_ssa_or_fresh(dst) {
                                        consts[dst.0 as usize] = Some(kv);
                                    }
                                    out.push(Inst::ConstI64 { dst, imm: kv });
                                } else {
                                    out.push(Inst::Mov { dst, src: chosen });
                                }
                            } else {
                                let (nt, nf) = if t_hit {
                                    (if_true, if_false)
                                } else {
                                    (if_false, if_true)
                                };
                                if is_ssa_or_fresh(dst) {
                                    if let (Some(ct), Some(cf)) =
                                        (get_const(&consts, nt), get_const(&consts, nf))
                                    {
                                        select_arms[dst.0 as usize] =
                                            Some((pcond, a, b, va, vb, ct, cf));
                                    }
                                }
                                out.push(Inst::Select {
                                    dst,
                                    cond: pcond,
                                    lhs: a,
                                    rhs: b,
                                    if_true: nt,
                                    if_false: nf,
                                });
                            }
                            continue;
                        }
                    }
                }
                if is_ssa_or_fresh(dst) {
                    if let (Some(ct), Some(cf)) =
                        (get_const(&consts, if_true), get_const(&consts, if_false))
                    {
                        if (lhs.0 as usize) < versions.len() && (rhs.0 as usize) < versions.len() {
                            select_arms[dst.0 as usize] = Some((
                                cond,
                                lhs,
                                rhs,
                                versions[lhs.0 as usize],
                                versions[rhs.0 as usize],
                                ct,
                                cf,
                            ));
                        }
                    }
                }
                out.push(*inst);
            }
            Inst::ShlImm { dst, src, shift } => {
                if let Some(a) = get_const(&consts, src) {
                    let imm = a.wrapping_shl(shift as u32);
                    if is_ssa_or_fresh(dst) {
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
                    if is_ssa_or_fresh(dst) {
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
                if is_ssa_or_fresh(lhs) && is_ssa_or_fresh(rhs) && lhs == rhs {
                    continue;
                }
                if let (Some(a), Some(b)) = (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    if a == b {
                        continue;
                    }
                }
                out.push(*inst);
            }
            Inst::GuardNotEq { lhs, rhs } => {
                if let (Some(a), Some(b)) = (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    if a != b {
                        continue;
                    }
                }
                out.push(*inst);
            }
            Inst::Label(_) | Inst::Jump { .. } => {
                select_arms.fill(None);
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
                select_arms.fill(None);
            }
            Inst::BranchEq {
                lhs,
                rhs,
                if_true,
                if_false,
            } => {
                let mut folded = false;
                if let (Some(a), Some(b)) = (get_const(&consts, lhs), get_const(&consts, rhs)) {
                    out.push(Inst::Jump {
                        target: if a == b { if_true } else { if_false },
                    });
                    folded = true;
                }
                if !folded {
                    let matched = if is_ssa_or_fresh(lhs) {
                        if let (Some(arms), Some(c)) =
                            (select_arms[lhs.0 as usize], get_const(&consts, rhs))
                        {
                            Some((arms, c))
                        } else if is_ssa_or_fresh(rhs) {
                            select_arms[rhs.0 as usize]
                                .and_then(|arms| get_const(&consts, lhs).map(|c| (arms, c)))
                        } else {
                            None
                        }
                    } else if is_ssa_or_fresh(rhs) {
                        select_arms[rhs.0 as usize]
                            .and_then(|arms| get_const(&consts, lhs).map(|c| (arms, c)))
                    } else {
                        None
                    };

                    if let Some(((pcond, a, b, va, vb, kt, kf), c)) = matched {
                        if versions[a.0 as usize] == va && versions[b.0 as usize] == vb {
                            let t_eq = kt == c;
                            let f_eq = kf == c;
                            if t_eq == f_eq {
                                out.push(Inst::Jump {
                                    target: if t_eq { if_true } else { if_false },
                                });
                                folded = true;
                            } else {
                                let (on_t, on_f) = if t_eq {
                                    (if_true, if_false)
                                } else {
                                    (if_false, if_true)
                                };
                                match pcond {
                                    SelectCond::Eq => {
                                        out.push(Inst::BranchEq {
                                            lhs: a,
                                            rhs: b,
                                            if_true: on_t,
                                            if_false: on_f,
                                        });
                                        folded = true;
                                    }
                                    SelectCond::Ne => {
                                        out.push(Inst::BranchEq {
                                            lhs: a,
                                            rhs: b,
                                            if_true: on_f,
                                            if_false: on_t,
                                        });
                                        folded = true;
                                    }
                                    SelectCond::Lt => {
                                        out.push(Inst::BranchLt {
                                            lhs: a,
                                            rhs: b,
                                            if_true: on_t,
                                            if_false: on_f,
                                        });
                                        folded = true;
                                    }
                                    SelectCond::Ult => {}
                                }
                            }
                        }
                    }
                }
                if !folded {
                    out.push(*inst);
                }
                select_arms.fill(None);
            }
            _ => out.push(*inst),
        }
    }

    IrFunction {
        num_vregs: next_vreg,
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
    let mut entry_consts: BTreeMap<i64, VReg> = BTreeMap::new();
    let mut block_consts: BTreeMap<i64, VReg> = BTreeMap::new();
    let mut in_entry = true;
    let mut out = Vec::with_capacity(func.insts.len());

    for inst in &func.insts {
        if let Some(dst) = inst_dst(inst) {
            if !is_ssa(&def_counts, dst) {
                block_tag_guards.retain(|&(v, _, _)| v != dst.0);
            }
        }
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
            Inst::Div { dst, lhs, rhs } => out.push(Inst::Div {
                dst,
                lhs: resolve_alias(&alias, lhs),
                rhs: resolve_alias(&alias, rhs),
            }),
            Inst::Mod { dst, lhs, rhs } => out.push(Inst::Mod {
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
                } else {
                    if block_tag_guards.contains(&g) {
                        continue;
                    }
                    block_tag_guards.insert(g);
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
                block_consts.clear();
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
                block_consts.clear();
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
                block_consts.clear();
                out.push(Inst::BranchEq {
                    lhs: resolve_alias(&alias, lhs),
                    rhs: resolve_alias(&alias, rhs),
                    if_true,
                    if_false,
                });
            }
            Inst::Select {
                dst,
                cond,
                lhs,
                rhs,
                if_true,
                if_false,
            } => out.push(Inst::Select {
                dst,
                cond,
                lhs: resolve_alias(&alias, lhs),
                rhs: resolve_alias(&alias, rhs),
                if_true: resolve_alias(&alias, if_true),
                if_false: resolve_alias(&alias, if_false),
            }),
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
            Inst::ConstI64 { dst, imm } => {
                if is_ssa(&def_counts, dst) {
                    if let Some(&prev) = entry_consts.get(&imm).or_else(|| block_consts.get(&imm)) {
                        alias[dst.0 as usize] = prev;
                        continue;
                    }
                    if in_entry {
                        entry_consts.insert(imm, dst);
                    } else {
                        block_consts.insert(imm, dst);
                    }
                }
                out.push(*inst);
            }
            Inst::Param { .. } | Inst::Reduce { .. } => out.push(*inst),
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
        Inst::Param { .. }
        | Inst::ConstI64 { .. }
        | Inst::Mov { .. }
        | Inst::Add { .. }
        | Inst::Sub { .. }
        | Inst::Mul { .. }
        | Inst::Div { .. }
        | Inst::Mod { .. }
        | Inst::BitAnd { .. }
        | Inst::BitOr { .. }
        | Inst::ShlImm { .. }
        | Inst::SarImm { .. }
        | Inst::GuardTagEq { .. }
        | Inst::GuardEq { .. }
        | Inst::GuardNotEq { .. }
        | Inst::Label(_)
        | Inst::Select { .. }
        | Inst::CallHelper { .. }
        | Inst::CallSlot { .. }
        | Inst::Reduce { .. }
        | Inst::Ret { .. } => [None, None],
    }
}

fn is_loop_reducible_and_dominated(
    func: &IrFunction,
    label_positions: &[Option<usize>],
    lpos: usize,
    bpos: usize,
    emit_before: usize,
) -> bool {
    for (i, inst) in func.insts.iter().enumerate() {
        for tgt in jump_targets(inst).into_iter().flatten() {
            if let Some(t) = label_positions.get(tgt.0 as usize).copied().flatten() {
                // Irreducible loop (side entry bypassing header `lpos`, e.g. coroutine
                // `l_dispatch -> l_resume`).
                if (i < lpos || i > bpos) && lpos < t && t <= bpos {
                    return false;
                }
                // External jump landing directly on `lpos` bypasses instructions hoisted
                // before `emit_before` (which always precedes `Label(lpos)`).
                if (i < emit_before || i > bpos) && t == lpos {
                    return false;
                }
            }
        }
    }
    true
}

fn has_preheader_jump(
    func: &IrFunction,
    label_positions: &[Option<usize>],
    lpos: usize,
    bpos: usize,
    min_pos: usize,
) -> bool {
    lpos > min_pos
        && lpos > 0
        && matches!(
            func.insts[lpos - 1],
            Inst::Jump { target }
                if label_positions
                    .get(target.0 as usize)
                    .copied()
                    .flatten()
                    .is_some_and(|tpos| tpos >= lpos && tpos <= bpos)
        )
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
    // skip irreducible or non-dominated loops without swallowing reducible inner loops,
    // and process non-overlapping reducible loops sequentially.
    loops.sort_by_key(|&(s, e)| (s, std::cmp::Reverse(e)));
    let mut selected: Vec<(usize, usize)> = Vec::new();
    let mut covered_until = 0usize;
    for (s, e) in loops {
        if s < covered_until {
            continue;
        }
        let preheader_jump = has_preheader_jump(func, &label_positions, s, e, covered_until);
        let emit_before = if preheader_jump { s - 1 } else { s };
        if !is_loop_reducible_and_dominated(func, &label_positions, s, e, emit_before) {
            continue;
        }
        selected.push((s, e));
        covered_until = e + 1;
    }
    if selected.is_empty() {
        return func.clone();
    }

    let mut out = Vec::with_capacity(func.insts.len());
    let mut cursor = 0usize;
    let mut available: BTreeSet<u16> = BTreeSet::new();

    for (lpos, bpos) in selected {
        let preheader_jump = has_preheader_jump(func, &label_positions, lpos, bpos, cursor);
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
                Inst::Select {
                    dst,
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                    ..
                } if is_ssa(&def_counts, dst)
                    && available.contains(&lhs.0)
                    && available.contains(&rhs.0)
                    && available.contains(&if_true.0)
                    && available.contains(&if_false.0) =>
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
        | Inst::Div { dst, .. }
        | Inst::Mod { dst, .. }
        | Inst::BitAnd { dst, .. }
        | Inst::BitOr { dst, .. }
        | Inst::ShlImm { dst, .. }
        | Inst::SarImm { dst, .. }
        | Inst::Select { dst, .. } => Some(dst),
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
                | Inst::Div { lhs, rhs, .. }
                | Inst::Mod { lhs, rhs, .. }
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
                Inst::Select {
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                    ..
                } => {
                    mark_use(lhs);
                    mark_use(rhs);
                    mark_use(if_true);
                    mark_use(if_false);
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
                Inst::Param { .. }
                | Inst::ConstI64 { .. }
                | Inst::Label(_)
                | Inst::Reduce { .. } => {}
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
                        frame <= crate::ir::MAX_FRAME_BYTES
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
                            Inst::Param { dst: cdst, index } => {
                                if index == 2 {
                                    out.push(Inst::Param {
                                        dst: rv(cdst),
                                        index: 2,
                                    });
                                } else {
                                    out.push(Inst::Mov {
                                        dst: rv(cdst),
                                        src: if index == 0 { arg0 } else { arg1 },
                                    });
                                }
                            }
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
                            Inst::Div {
                                dst: cdst,
                                lhs,
                                rhs,
                            } => out.push(Inst::Div {
                                dst: rv(cdst),
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                            }),
                            Inst::Mod {
                                dst: cdst,
                                lhs,
                                rhs,
                            } => out.push(Inst::Mod {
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
                            Inst::Select {
                                dst: cdst,
                                cond,
                                lhs,
                                rhs,
                                if_true,
                                if_false,
                            } => out.push(Inst::Select {
                                dst: rv(cdst),
                                cond,
                                lhs: rv(lhs),
                                rhs: rv(rhs),
                                if_true: rv(if_true),
                                if_false: rv(if_false),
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
                            Inst::Reduce { cost } => out.push(Inst::Reduce { cost }),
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

pub fn compact_vregs(func: &IrFunction) -> IrFunction {
    let mut used = BTreeSet::new();
    for inst in &func.insts {
        match *inst {
            Inst::Param { dst, .. } | Inst::ConstI64 { dst, .. } => {
                used.insert(dst.0);
            }
            Inst::Mov { dst, src }
            | Inst::ShlImm { dst, src, .. }
            | Inst::SarImm { dst, src, .. } => {
                used.insert(dst.0);
                used.insert(src.0);
            }
            Inst::Add { dst, lhs, rhs }
            | Inst::Sub { dst, lhs, rhs }
            | Inst::Mul { dst, lhs, rhs }
            | Inst::Div { dst, lhs, rhs }
            | Inst::Mod { dst, lhs, rhs }
            | Inst::BitAnd { dst, lhs, rhs }
            | Inst::BitOr { dst, lhs, rhs }
            | Inst::CallHelper {
                dst,
                arg0: lhs,
                arg1: rhs,
                ..
            }
            | Inst::CallSlot {
                dst,
                arg0: lhs,
                arg1: rhs,
                ..
            } => {
                used.insert(dst.0);
                used.insert(lhs.0);
                used.insert(rhs.0);
            }
            Inst::Select {
                dst,
                lhs,
                rhs,
                if_true,
                if_false,
                ..
            } => {
                used.insert(dst.0);
                used.insert(lhs.0);
                used.insert(rhs.0);
                used.insert(if_true.0);
                used.insert(if_false.0);
            }
            Inst::GuardTagEq { src, .. } | Inst::Ret { src } => {
                used.insert(src.0);
            }
            Inst::GuardEq { lhs, rhs }
            | Inst::GuardNotEq { lhs, rhs }
            | Inst::BranchLt { lhs, rhs, .. }
            | Inst::BranchEq { lhs, rhs, .. } => {
                used.insert(lhs.0);
                used.insert(rhs.0);
            }
            Inst::Label(_) | Inst::Jump { .. } | Inst::Reduce { .. } => {}
        }
    }

    let remap: BTreeMap<u16, u16> = used
        .into_iter()
        .enumerate()
        .map(|(new_id, old_id)| (old_id, new_id as u16))
        .collect();
    let rv = |v: VReg| VReg(remap[&v.0]);

    let mut insts = func.insts.clone();
    for inst in &mut insts {
        match inst {
            Inst::Param { dst, .. } | Inst::ConstI64 { dst, .. } => *dst = rv(*dst),
            Inst::Mov { dst, src }
            | Inst::ShlImm { dst, src, .. }
            | Inst::SarImm { dst, src, .. } => {
                *dst = rv(*dst);
                *src = rv(*src);
            }
            Inst::Add { dst, lhs, rhs }
            | Inst::Sub { dst, lhs, rhs }
            | Inst::Mul { dst, lhs, rhs }
            | Inst::Div { dst, lhs, rhs }
            | Inst::Mod { dst, lhs, rhs }
            | Inst::BitAnd { dst, lhs, rhs }
            | Inst::BitOr { dst, lhs, rhs } => {
                *dst = rv(*dst);
                *lhs = rv(*lhs);
                *rhs = rv(*rhs);
            }
            Inst::Select {
                dst,
                lhs,
                rhs,
                if_true,
                if_false,
                ..
            } => {
                *dst = rv(*dst);
                *lhs = rv(*lhs);
                *rhs = rv(*rhs);
                *if_true = rv(*if_true);
                *if_false = rv(*if_false);
            }
            Inst::CallHelper {
                dst, arg0, arg1, ..
            }
            | Inst::CallSlot {
                dst, arg0, arg1, ..
            } => {
                *dst = rv(*dst);
                *arg0 = rv(*arg0);
                *arg1 = rv(*arg1);
            }
            Inst::GuardTagEq { src, .. } | Inst::Ret { src } => *src = rv(*src),
            Inst::GuardEq { lhs, rhs }
            | Inst::GuardNotEq { lhs, rhs }
            | Inst::BranchLt { lhs, rhs, .. }
            | Inst::BranchEq { lhs, rhs, .. } => {
                *lhs = rv(*lhs);
                *rhs = rv(*rhs);
            }
            Inst::Label(_) | Inst::Jump { .. } | Inst::Reduce { .. } => {}
        }
    }

    IrFunction {
        num_vregs: remap.len() as u16,
        num_labels: func.num_labels,
        insts,
    }
}

#[inline]
fn set_bit(bs: &mut [u64], v: u16) {
    let idx = (v as usize) >> 6;
    if idx < bs.len() {
        bs[idx] |= 1u64 << ((v as usize) & 63);
    }
}

#[inline]
fn test_bit(bs: &[u64], v: u16) -> bool {
    let idx = (v as usize) >> 6;
    idx < bs.len() && (bs[idx] & (1u64 << ((v as usize) & 63))) != 0
}

pub fn coalesce_vregs(func: &IrFunction) -> IrFunction {
    let func = compact_vregs(func);
    let n = func.num_vregs as usize;
    if n == 0 || func.insts.is_empty() {
        return func;
    }
    let words = n.div_ceil(64);

    let len = func.insts.len();
    let mut label_pos = vec![0usize; func.num_labels as usize];
    for (i, inst) in func.insts.iter().enumerate() {
        if let Inst::Label(l) = *inst {
            if let Some(slot) = label_pos.get_mut(l.0 as usize) {
                *slot = i;
            }
        }
    }

    let mut succs: Vec<Vec<usize>> = Vec::with_capacity(len);
    for (i, inst) in func.insts.iter().enumerate() {
        match *inst {
            Inst::Jump { target } => succs.push(vec![label_pos[target.0 as usize]]),
            Inst::BranchLt {
                if_true, if_false, ..
            }
            | Inst::BranchEq {
                if_true, if_false, ..
            } => succs.push(vec![
                label_pos[if_true.0 as usize],
                label_pos[if_false.0 as usize],
            ]),
            Inst::Ret { .. } => succs.push(Vec::new()),
            _ => {
                if i + 1 < len {
                    succs.push(vec![i + 1]);
                } else {
                    succs.push(Vec::new());
                }
            }
        }
    }

    let mut defs = vec![0u64; len * words];
    let mut uses = vec![0u64; len * words];
    let mut in_loop = vec![false; len];

    for (i, inst) in func.insts.iter().enumerate() {
        for tgt in jump_targets(inst).into_iter().flatten() {
            let start = label_pos[tgt.0 as usize];
            if start < i {
                for f in &mut in_loop[start..=i] {
                    *f = true;
                }
            }
        }
        let def_row = &mut defs[i * words..(i + 1) * words];
        if let Some(d) = inst_dst(inst) {
            set_bit(def_row, d.0);
        }
        let use_row = &mut uses[i * words..(i + 1) * words];
        match *inst {
            Inst::Mov { src, .. }
            | Inst::ShlImm { src, .. }
            | Inst::SarImm { src, .. }
            | Inst::GuardTagEq { src, .. }
            | Inst::Ret { src } => set_bit(use_row, src.0),
            Inst::Add { lhs, rhs, .. }
            | Inst::Sub { lhs, rhs, .. }
            | Inst::Mul { lhs, rhs, .. }
            | Inst::Div { lhs, rhs, .. }
            | Inst::Mod { lhs, rhs, .. }
            | Inst::BitAnd { lhs, rhs, .. }
            | Inst::BitOr { lhs, rhs, .. }
            | Inst::GuardEq { lhs, rhs }
            | Inst::GuardNotEq { lhs, rhs }
            | Inst::BranchLt { lhs, rhs, .. }
            | Inst::BranchEq { lhs, rhs, .. }
            | Inst::CallHelper {
                arg0: lhs,
                arg1: rhs,
                ..
            }
            | Inst::CallSlot {
                arg0: lhs,
                arg1: rhs,
                ..
            } => {
                set_bit(use_row, lhs.0);
                set_bit(use_row, rhs.0);
            }
            Inst::Select {
                lhs,
                rhs,
                if_true,
                if_false,
                ..
            } => {
                set_bit(use_row, lhs.0);
                set_bit(use_row, rhs.0);
                set_bit(use_row, if_true.0);
                set_bit(use_row, if_false.0);
            }
            Inst::Param { .. }
            | Inst::ConstI64 { .. }
            | Inst::Label(_)
            | Inst::Jump { .. }
            | Inst::Reduce { .. } => {}
        }
    }

    let mut live_in = vec![0u64; len * words];
    let mut live_out = vec![0u64; len * words];
    let mut out_b = vec![0u64; words];
    let mut in_b = vec![0u64; words];

    loop {
        let mut changed = false;
        for i in (0..len).rev() {
            out_b.fill(0);
            for &s in &succs[i] {
                let sin = &live_in[s * words..(s + 1) * words];
                for w in 0..words {
                    out_b[w] |= sin[w];
                }
            }
            let def_i = &defs[i * words..(i + 1) * words];
            let use_i = &uses[i * words..(i + 1) * words];
            for w in 0..words {
                in_b[w] = use_i[w] | (out_b[w] & !def_i[w]);
            }
            let lo_i = &mut live_out[i * words..(i + 1) * words];
            if out_b.as_slice() != lo_i {
                lo_i.copy_from_slice(&out_b);
                changed = true;
            }
            let li_i = &mut live_in[i * words..(i + 1) * words];
            if in_b.as_slice() != li_i {
                li_i.copy_from_slice(&in_b);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut adj = vec![0u64; n * words];
    for i in 0..len {
        let lin = &live_in[i * words..(i + 1) * words];
        let lout = &live_out[i * words..(i + 1) * words];
        let def_i = &defs[i * words..(i + 1) * words];
        for u in 0..n {
            if test_bit(lin, u as u16) {
                let row = &mut adj[u * words..(u + 1) * words];
                for w in 0..words {
                    row[w] |= lin[w];
                }
                row[u >> 6] &= !(1u64 << (u & 63));
            }
            if test_bit(def_i, u as u16) {
                {
                    let row = &mut adj[u * words..(u + 1) * words];
                    for w in 0..words {
                        row[w] |= lout[w];
                    }
                    row[u >> 6] &= !(1u64 << (u & 63));
                }
                for v in 0..n {
                    if u != v && test_bit(lout, v as u16) {
                        set_bit(&mut adj[v * words..(v + 1) * words], u as u16);
                    }
                }
            }
        }
    }

    let mut weights = vec![0u64; n];
    for i in 0..len {
        let w = if in_loop[i] { 16u64 } else { 1u64 };
        let def_i = &defs[i * words..(i + 1) * words];
        let use_i = &uses[i * words..(i + 1) * words];
        for v in 0..n {
            if test_bit(def_i, v as u16) {
                weights[v] += w;
            }
            if test_bit(use_i, v as u16) {
                weights[v] += w;
            }
        }
    }

    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| weights[b].cmp(&weights[a]).then_with(|| a.cmp(&b)));

    let mut colors = vec![u16::MAX; n];
    let mut num_colors = 0u16;
    let mut used_colors = vec![0u64; words];
    for v in order {
        used_colors.fill(0);
        let adj_v = &adj[v * words..(v + 1) * words];
        for u in 0..n {
            if test_bit(adj_v, u as u16) && colors[u] != u16::MAX {
                set_bit(&mut used_colors, colors[u]);
            }
        }
        let mut c = 0u16;
        while test_bit(&used_colors, c) {
            c += 1;
        }
        colors[v] = c;
        if c + 1 > num_colors {
            num_colors = c + 1;
        }
    }

    let rv = |v: VReg| VReg(colors[v.0 as usize]);
    let mut insts = func.insts;
    for inst in &mut insts {
        match inst {
            Inst::Param { dst, .. } | Inst::ConstI64 { dst, .. } => *dst = rv(*dst),
            Inst::Mov { dst, src }
            | Inst::ShlImm { dst, src, .. }
            | Inst::SarImm { dst, src, .. } => {
                *dst = rv(*dst);
                *src = rv(*src);
            }
            Inst::Add { dst, lhs, rhs }
            | Inst::Sub { dst, lhs, rhs }
            | Inst::Mul { dst, lhs, rhs }
            | Inst::Div { dst, lhs, rhs }
            | Inst::Mod { dst, lhs, rhs }
            | Inst::BitAnd { dst, lhs, rhs }
            | Inst::BitOr { dst, lhs, rhs } => {
                *dst = rv(*dst);
                *lhs = rv(*lhs);
                *rhs = rv(*rhs);
            }
            Inst::Select {
                dst,
                lhs,
                rhs,
                if_true,
                if_false,
                ..
            } => {
                *dst = rv(*dst);
                *lhs = rv(*lhs);
                *rhs = rv(*rhs);
                *if_true = rv(*if_true);
                *if_false = rv(*if_false);
            }
            Inst::CallHelper {
                dst, arg0, arg1, ..
            }
            | Inst::CallSlot {
                dst, arg0, arg1, ..
            } => {
                *dst = rv(*dst);
                *arg0 = rv(*arg0);
                *arg1 = rv(*arg1);
            }
            Inst::GuardTagEq { src, .. } | Inst::Ret { src } => *src = rv(*src),
            Inst::GuardEq { lhs, rhs }
            | Inst::GuardNotEq { lhs, rhs }
            | Inst::BranchLt { lhs, rhs, .. }
            | Inst::BranchEq { lhs, rhs, .. } => {
                *lhs = rv(*lhs);
                *rhs = rv(*rhs);
            }
            Inst::Label(_) | Inst::Jump { .. } | Inst::Reduce { .. } => {}
        }
    }

    IrFunction {
        num_vregs: num_colors,
        num_labels: func.num_labels,
        insts,
    }
}

pub fn inject_reductions(func: &IrFunction, cost: u16) -> IrFunction {
    let mut label_pos = vec![usize::MAX; func.num_labels as usize];
    for (i, inst) in func.insts.iter().enumerate() {
        if let Inst::Label(l) = *inst {
            if let Some(slot) = label_pos.get_mut(l.0 as usize) {
                *slot = i;
            }
        }
    }

    let mut back_targets = vec![false; func.num_labels as usize];
    for (i, inst) in func.insts.iter().enumerate() {
        for tgt in jump_targets(inst).into_iter().flatten() {
            let lpos = label_pos[tgt.0 as usize];
            if lpos < i {
                back_targets[tgt.0 as usize] = true;
            }
        }
    }

    let mut out = Vec::with_capacity(func.insts.len() + 4);
    let mut inserted_entry = false;
    for inst in &func.insts {
        if !inserted_entry && !matches!(inst, Inst::Param { .. }) {
            out.push(Inst::Reduce { cost });
            inserted_entry = true;
        }
        out.push(*inst);
        if let Inst::Label(l) = *inst {
            if back_targets.get(l.0 as usize).copied().unwrap_or(false) {
                out.push(Inst::Reduce { cost });
            }
        }
    }
    if !inserted_entry {
        out.push(Inst::Reduce { cost });
    }

    IrFunction {
        num_vregs: func.num_vregs,
        num_labels: func.num_labels,
        insts: out,
    }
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
            cur = coalesce_vregs(&cur);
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
            cur = hoist_loop_invariants(&cur);
            cur = fold_constants_and_identities(&cur);
            cur = propagate_copies_and_dedup_guards(&cur);
            cur = eliminate_dead_code(&cur);
            cur = coalesce_vregs(&cur);
            cur.validate()?;
            Ok(OptResult {
                func: cur,
                inlined_deps,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::IrBuilder;

    #[test]
    fn licm_skips_irreducible_loop_with_side_entry() {
        let mut b = IrBuilder::new();
        let flag = b.param(0);
        let acc = b.param(1);
        let zero = b.const_i64(0);
        let l_dispatch = b.new_label();
        let l_fresh = b.new_label();
        let l_head = b.new_label();
        let l_body = b.new_label();
        let l_resume = b.new_label();
        let l_exit = b.new_label();

        b.branch_eq(flag, zero, l_fresh, l_dispatch);
        b.bind_label(l_dispatch);
        b.jump(l_resume);

        b.bind_label(l_fresh);
        b.bind_label(l_head);
        b.branch_lt(acc, zero, l_exit, l_body);
        b.bind_label(l_body);
        let k = b.const_i64(99);
        let inv = b.add(flag, zero);
        b.bind_label(l_resume);
        let s1 = b.add(acc, k);
        let s2 = b.add(s1, inv);
        b.mov(acc, s2);
        b.jump(l_head);
        b.bind_label(l_exit);
        b.ret(acc);

        let raw = b.build().expect("raw");
        let out = hoist_loop_invariants(&raw);
        let head_pos = out
            .insts
            .iter()
            .position(|i| *i == Inst::Label(l_head))
            .expect("head label");
        let const_pos = out
            .insts
            .iter()
            .position(|i| matches!(i, Inst::ConstI64 { imm: 99, .. }))
            .expect("const 99");
        assert!(
            const_pos > head_pos,
            "LICM must not hoist ConstI64 out of an irreducible loop with side entry l_resume"
        );
        assert_eq!(out, raw);
    }

    #[test]
    fn licm_skips_loop_with_external_jump_bypassing_preheader() {
        // Case 1: preheader_jump (`emit_before == lpos - 1`) bypassed by jump to `l_head`.
        let mut b = IrBuilder::new();
        let n = b.param(0);
        let bypass = b.param(1);
        let zero = b.const_i64(0);
        let i = b.const_i64(0);
        let l_entry_jump = b.new_label();
        let l_head = b.new_label();
        let l_body = b.new_label();
        let l_exit = b.new_label();

        b.branch_eq(bypass, zero, l_entry_jump, l_head);
        b.bind_label(l_entry_jump);
        b.jump(l_head);
        b.bind_label(l_head);
        b.branch_lt(i, n, l_body, l_exit);
        b.bind_label(l_body);
        let k = b.const_i64(7);
        let next_i = b.add(i, k);
        b.mov(i, next_i);
        b.jump(l_head);
        b.bind_label(l_exit);
        b.ret(i);

        let raw = b.build().expect("raw");
        let out = hoist_loop_invariants(&raw);
        assert_eq!(out, raw, "must not hoist when external edge jumps directly to l_head");

        // Case 2: no preheader_jump (`emit_before == lpos`) bypassed by jump to `l_head`.
        let mut b2 = IrBuilder::new();
        let n2 = b2.param(0);
        let bypass2 = b2.param(1);
        let zero2 = b2.const_i64(0);
        let i2 = b2.const_i64(0);
        let l_fall = b2.new_label();
        let l_head2 = b2.new_label();
        let l_body2 = b2.new_label();
        let l_exit2 = b2.new_label();

        b2.branch_eq(bypass2, zero2, l_fall, l_head2);
        b2.bind_label(l_fall);
        b2.bind_label(l_head2);
        b2.branch_lt(i2, n2, l_body2, l_exit2);
        b2.bind_label(l_body2);
        let k2 = b2.const_i64(13);
        let next_i2 = b2.add(i2, k2);
        b2.mov(i2, next_i2);
        b2.jump(l_head2);
        b2.bind_label(l_exit2);
        b2.ret(i2);

        let raw2 = b2.build().expect("raw2");
        let out2 = hoist_loop_invariants(&raw2);
        assert_eq!(
            out2, raw2,
            "must not hoist before Label(l_head) when external edge jumps directly to l_head"
        );
    }

    #[test]
    fn licm_hoists_reducible_loop_and_inner_loop_inside_irreducible_outer() {
        let mut b = IrBuilder::new();
        let flag = b.param(0);
        let n = b.param(1);
        let zero = b.const_i64(0);
        let one = b.const_i64(1);
        let i = b.const_i64(0);
        let l_dispatch = b.new_label();
        let l_fresh = b.new_label();
        let l_outer = b.new_label();
        let l_resume = b.new_label();
        let l_inner = b.new_label();
        let l_inner_body = b.new_label();
        let l_inner_exit = b.new_label();
        let l_outer_exit = b.new_label();

        b.branch_eq(flag, zero, l_fresh, l_dispatch);
        b.bind_label(l_dispatch);
        b.jump(l_resume);

        b.bind_label(l_fresh);
        b.bind_label(l_outer);
        let outer_k = b.const_i64(111);
        b.bind_label(l_resume);
        let _ = b.add(flag, outer_k);
        b.bind_label(l_inner);
        b.branch_lt(i, n, l_inner_body, l_inner_exit);
        b.bind_label(l_inner_body);
        let inner_k = b.const_i64(222);
        let inner_alu = b.add(inner_k, one);
        let ni = b.add(i, inner_alu);
        b.mov(i, ni);
        b.jump(l_inner);
        b.bind_label(l_inner_exit);
        b.branch_lt(i, n, l_outer, l_outer_exit);
        b.bind_label(l_outer_exit);
        b.ret(i);

        let raw = b.build().expect("raw");
        let out = hoist_loop_invariants(&raw);
        let outer_pos = out
            .insts
            .iter()
            .position(|inst| *inst == Inst::Label(l_outer))
            .expect("outer label");
        let outer_k_pos = out
            .insts
            .iter()
            .position(|inst| matches!(inst, Inst::ConstI64 { imm: 111, .. }))
            .expect("outer const 111");
        let inner_pos = out
            .insts
            .iter()
            .position(|inst| *inst == Inst::Label(l_inner))
            .expect("inner label");
        let inner_k_pos = out
            .insts
            .iter()
            .position(|inst| matches!(inst, Inst::ConstI64 { imm: 222, .. }))
            .expect("inner const 222");
        let inner_alu_pos = out
            .insts
            .iter()
            .position(|inst| matches!(inst, Inst::Add { dst, .. } if *dst == inner_alu))
            .expect("inner alu");

        assert!(
            outer_k_pos > outer_pos,
            "outer irreducible loop invariant must NOT be hoisted"
        );
        assert!(
            inner_k_pos > outer_pos && inner_k_pos < inner_pos,
            "inner reducible loop ConstI64 should be hoisted before l_inner"
        );
        assert!(
            inner_alu_pos > outer_pos && inner_alu_pos < inner_pos,
            "inner reducible loop ALU should be hoisted before l_inner"
        );
    }

    #[test]
    fn fold_constants_clears_select_arms_across_labels() {
        let mut b = IrBuilder::new();
        let a = b.param(0);
        let limit = b.param(1);
        let one = b.const_i64(1);
        let zero = b.const_i64(0);
        let l_loop = b.new_label();
        let l_exit = b.new_label();

        // `s` captures `a < limit` before the loop.
        let s = b.select(SelectCond::Lt, a, limit, one, zero);
        b.bind_label(l_loop);
        // Inside the loop, `a` is mutated after `t = s + 1`. Linear `versions[a]`
        // has not changed at `t`, so folding `t` into a new `Select` over `a`
        // would read the updated `a` on iteration 2.
        let t = b.add(s, one);
        let na = b.add(a, one);
        b.mov(a, na);
        b.branch_lt(a, limit, l_loop, l_exit);
        b.bind_label(l_exit);
        b.ret(t);

        let raw = b.build().expect("raw");
        let folded = fold_constants_and_identities(&raw);
        let select_count = folded
            .insts
            .iter()
            .filter(|i| matches!(i, Inst::Select { .. }))
            .count();
        assert_eq!(
            select_count, 1,
            "must not duplicate Select across a Label into a loop"
        );
        assert!(
            folded.insts.iter().any(|i| matches!(i, Inst::Add { lhs, rhs, .. } if *lhs == s && *rhs == one)),
            "t = s + 1 must remain an Add across Label"
        );
    }
}
