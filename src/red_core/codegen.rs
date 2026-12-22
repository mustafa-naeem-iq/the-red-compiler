use crate::ir::{Inst, IrError, IrFunction, LabelId, SelectCond, VReg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VRegLoc {
    Reg(u8),
    StackOffset(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegAllocPlan {
    pub locs: Vec<VRegLoc>,
    pub saved_regs: Vec<u8>,
    pub frame_bytes: usize,
}

const AARCH64_CALLEE_SAVED: &[u8] = &[19, 20, 21, 22, 23, 24, 25, 26, 27];
const X86_64_CALLEE_SAVED: &[u8] = &[3, 12, 13, 14, 15]; // rbx, r12, r13, r14, r15

pub fn allocate_registers(func: &IrFunction, phys_pool: &[u8]) -> RegAllocPlan {
    let n = func.num_vregs as usize;
    let mut scores = vec![0u64; n];

    let mut label_pos = vec![0usize; func.num_labels as usize];
    for (idx, inst) in func.insts.iter().enumerate() {
        if let Inst::Label(l) = *inst {
            label_pos[l.0 as usize] = idx;
        }
    }

    let mut in_loop = vec![false; func.insts.len()];
    for (idx, inst) in func.insts.iter().enumerate() {
        let targets: [Option<LabelId>; 2] = match *inst {
            Inst::Jump { target } => [Some(target), None],
            Inst::BranchLt {
                if_true, if_false, ..
            }
            | Inst::BranchEq {
                if_true, if_false, ..
            } => [Some(if_true), Some(if_false)],
            _ => [None, None],
        };
        for t in targets.into_iter().flatten() {
            let start = label_pos[t.0 as usize];
            if start < idx {
                for flag in &mut in_loop[start..=idx] {
                    *flag = true;
                }
            }
        }
    }

    for (idx, inst) in func.insts.iter().enumerate() {
        let w = if in_loop[idx] { 16u64 } else { 1u64 };
        let mut bump = |v: VReg| {
            if let Some(slot) = scores.get_mut(v.0 as usize) {
                *slot = slot.saturating_add(w);
            }
        };
        match *inst {
            Inst::Param { dst, .. } | Inst::ConstI64 { dst, .. } => bump(dst),
            Inst::Mov { dst, src }
            | Inst::ShlImm { dst, src, .. }
            | Inst::SarImm { dst, src, .. } => {
                bump(dst);
                bump(src);
            }
            Inst::Add { dst, lhs, rhs }
            | Inst::Sub { dst, lhs, rhs }
            | Inst::Mul { dst, lhs, rhs }
            | Inst::Div { dst, lhs, rhs }
            | Inst::Mod { dst, lhs, rhs }
            | Inst::BitAnd { dst, lhs, rhs }
            | Inst::BitOr { dst, lhs, rhs } => {
                bump(dst);
                bump(lhs);
                bump(rhs);
            }
            Inst::GuardTagEq { src, .. } => bump(src),
            Inst::GuardEq { lhs, rhs }
            | Inst::GuardNotEq { lhs, rhs }
            | Inst::BranchLt { lhs, rhs, .. }
            | Inst::BranchEq { lhs, rhs, .. } => {
                bump(lhs);
                bump(rhs);
            }
            Inst::Select {
                dst,
                lhs,
                rhs,
                if_true,
                if_false,
                ..
            } => {
                bump(dst);
                bump(lhs);
                bump(rhs);
                bump(if_true);
                bump(if_false);
            }
            Inst::CallHelper {
                dst, arg0, arg1, ..
            }
            | Inst::CallSlot {
                dst, arg0, arg1, ..
            } => {
                bump(dst);
                bump(arg0);
                bump(arg1);
            }
            Inst::Ret { src } => bump(src),
            Inst::Label(_) | Inst::Jump { .. } | Inst::Reduce { .. } => {}
        }
    }

    let mut ranked: Vec<(u64, u16)> = scores
        .iter()
        .enumerate()
        .map(|(i, &s)| (s, i as u16))
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let reg_slots = ranked.len().min(phys_pool.len());
    let mut locs = vec![VRegLoc::StackOffset(0); n];
    let mut saved_regs = Vec::with_capacity(reg_slots);

    for (i, &(_score, vreg_idx)) in ranked.iter().take(reg_slots).enumerate() {
        let phys = phys_pool[i];
        locs[vreg_idx as usize] = VRegLoc::Reg(phys);
        saved_regs.push(phys);
    }

    let spill_base_slots = 3 + saved_regs.len();
    let spill_count = ranked.len() - reg_slots;
    for (spill_idx, &(_score, vreg_idx)) in ranked.iter().skip(reg_slots).enumerate() {
        locs[vreg_idx as usize] = VRegLoc::StackOffset((spill_base_slots + spill_idx) * 8);
    }

    let total_slots = spill_base_slots + spill_count;
    let frame_bytes = (total_slots * 8 + 15) & !15;

    RegAllocPlan {
        locs,
        saved_regs,
        frame_bytes,
    }
}

mod aarch64 {
    use super::*;

    const COND_EQ: u8 = 0x0;
    const COND_NE: u8 = 0x1;
    const COND_LT: u8 = 0xB;

    enum Fixup {
        BCond {
            pos: usize,
            cond: u8,
            target: LabelId,
        },
        BUncond {
            pos: usize,
            target: LabelId,
        },
        BDeopt {
            pos: usize,
            cond: u8,
        },
        TbDeopt {
            pos: usize,
            reg: u8,
            bit: u8,
            is_tbnz: bool,
        },
        CbnzDeopt {
            pos: usize,
            reg: u8,
        },
    }

    fn emit_u32(out: &mut Vec<u8>, insn: u32) {
        out.extend_from_slice(&insn.to_le_bytes());
    }

    fn patch_u32(out: &mut [u8], pos: usize, insn: u32) {
        out[pos..pos + 4].copy_from_slice(&insn.to_le_bytes());
    }

    fn ldr_sp(out: &mut Vec<u8>, reg: u8, offset: usize) {
        let imm12 = (offset / 8) as u32;
        emit_u32(out, 0xF940_03E0 | (imm12 << 10) | (reg as u32));
    }

    fn str_sp(out: &mut Vec<u8>, reg: u8, offset: usize) {
        let imm12 = (offset / 8) as u32;
        emit_u32(out, 0xF900_03E0 | (imm12 << 10) | (reg as u32));
    }

    fn ldr_base(out: &mut Vec<u8>, dst: u8, base: u8, offset: usize) {
        let imm12 = (offset / 8) as u32;
        emit_u32(
            out,
            0xF940_0000 | (imm12 << 10) | ((base as u32) << 5) | (dst as u32),
        );
    }

    fn str_base(out: &mut Vec<u8>, src: u8, base: u8, offset: usize) {
        let imm12 = (offset / 8) as u32;
        emit_u32(
            out,
            0xF900_0000 | (imm12 << 10) | ((base as u32) << 5) | (src as u32),
        );
    }

    fn mov_imm64(out: &mut Vec<u8>, reg: u8, val: u64) {
        let chunk0 = (val & 0xFFFF) as u32;
        emit_u32(out, 0xD280_0000 | (chunk0 << 5) | (reg as u32));
        for hw in 1..4u32 {
            let chunk = ((val >> (hw * 16)) & 0xFFFF) as u32;
            if chunk != 0 {
                emit_u32(out, 0xF280_0000 | (hw << 21) | (chunk << 5) | (reg as u32));
            }
        }
    }

    fn mov_reg(out: &mut Vec<u8>, dst: u8, src: u8) {
        if dst != src {
            emit_u32(out, 0xAA00_03E0 | ((src as u32) << 16) | (dst as u32));
        }
    }

    fn ensure_reg(out: &mut Vec<u8>, loc: VRegLoc, scratch: u8) -> u8 {
        match loc {
            VRegLoc::Reg(r) => r,
            VRegLoc::StackOffset(off) => {
                ldr_sp(out, scratch, off);
                scratch
            }
        }
    }

    fn store_loc(out: &mut Vec<u8>, src_reg: u8, dst: VRegLoc) {
        match dst {
            VRegLoc::Reg(r) => mov_reg(out, r, src_reg),
            VRegLoc::StackOffset(off) => str_sp(out, src_reg, off),
        }
    }

    fn emit_binop(out: &mut Vec<u8>, base_opc: u32, dst: VRegLoc, lhs: VRegLoc, rhs: VRegLoc) {
        let lh = ensure_reg(out, lhs, 9);
        let rh = ensure_reg(out, rhs, 10);
        let d = match dst {
            VRegLoc::Reg(r) => r,
            VRegLoc::StackOffset(_) => 9,
        };
        emit_u32(
            out,
            base_opc | ((rh as u32) << 16) | ((lh as u32) << 5) | (d as u32),
        );
        if let VRegLoc::StackOffset(off) = dst {
            str_sp(out, 9, off);
        }
    }

    fn emit_cmp(out: &mut Vec<u8>, lhs: VRegLoc, rhs: VRegLoc) {
        let lh = ensure_reg(out, lhs, 9);
        let rh = ensure_reg(out, rhs, 10);
        emit_u32(out, 0xEB00_001F | ((rh as u32) << 16) | ((lh as u32) << 5));
    }

    fn emit_epilogue(out: &mut Vec<u8>, frame_bytes: usize, saved_regs: &[u8]) {
        ldr_sp(out, 28, 0);
        for (i, &reg) in saved_regs.iter().enumerate() {
            ldr_sp(out, reg, (3 + i) * 8);
        }
        if frame_bytes <= 4080 {
            emit_u32(out, 0x9100_03FF | ((frame_bytes as u32) << 10)); // add sp, sp, #frame
        } else {
            mov_imm64(out, 11, frame_bytes as u64);
            emit_u32(out, 0x8B2B_63FF); // add sp, sp, x11, uxtx
        }
        emit_u32(out, 0xA8C1_7BFD); // ldp x29, x30, [sp], #16
        emit_u32(out, 0xD65F_03C0); // ret
    }

    pub fn compile(func: &IrFunction, phys_pool: &[u8]) -> Vec<u8> {
        let plan = allocate_registers(func, phys_pool);
        let frame_bytes = plan.frame_bytes;
        let loc = |v: VReg| plan.locs[v.0 as usize];
        let mut out = Vec::with_capacity(func.insts.len() * 16);
        let mut labels = vec![0usize; func.num_labels as usize];
        let mut fixups = Vec::new();
        let mut has_guards = false;

        // Prologue: stp x29, x30, [sp, #-16]!; mov x29, sp; sub sp, sp, #frame
        emit_u32(&mut out, 0xA9BF_7BFD);
        emit_u32(&mut out, 0x9100_03FD);
        if frame_bytes <= 4080 {
            emit_u32(&mut out, 0xD100_03FF | ((frame_bytes as u32) << 10));
        } else {
            mov_imm64(&mut out, 11, frame_bytes as u64);
            emit_u32(&mut out, 0xCB2B_63FF); // sub sp, sp, x11, uxtx
        }
        str_sp(&mut out, 28, 0);
        mov_reg(&mut out, 28, 0);
        str_sp(&mut out, 1, 8);
        str_sp(&mut out, 2, 16);
        for (i, &reg) in plan.saved_regs.iter().enumerate() {
            str_sp(&mut out, reg, (3 + i) * 8);
        }

        for inst in &func.insts {
            match *inst {
                Inst::Param { dst, index } => {
                    if index == 2 {
                        match loc(dst) {
                            VRegLoc::Reg(r) => ldr_base(&mut out, r, 28, 40),
                            VRegLoc::StackOffset(off) => {
                                ldr_base(&mut out, 9, 28, 40);
                                str_sp(&mut out, 9, off);
                            }
                        }
                    } else {
                        let src_off = if index == 0 { 8 } else { 16 };
                        match loc(dst) {
                            VRegLoc::Reg(r) => ldr_sp(&mut out, r, src_off),
                            VRegLoc::StackOffset(off) => {
                                ldr_sp(&mut out, 9, src_off);
                                str_sp(&mut out, 9, off);
                            }
                        }
                    }
                }
                Inst::ConstI64 { dst, imm } => match loc(dst) {
                    VRegLoc::Reg(r) => mov_imm64(&mut out, r, imm as u64),
                    VRegLoc::StackOffset(off) => {
                        mov_imm64(&mut out, 9, imm as u64);
                        str_sp(&mut out, 9, off);
                    }
                },
                Inst::Mov { dst, src } => match (loc(dst), loc(src)) {
                    (VRegLoc::Reg(d), VRegLoc::Reg(s)) => mov_reg(&mut out, d, s),
                    (VRegLoc::Reg(d), VRegLoc::StackOffset(off)) => ldr_sp(&mut out, d, off),
                    (VRegLoc::StackOffset(off), VRegLoc::Reg(s)) => str_sp(&mut out, s, off),
                    (VRegLoc::StackOffset(doff), VRegLoc::StackOffset(soff)) => {
                        ldr_sp(&mut out, 9, soff);
                        str_sp(&mut out, 9, doff);
                    }
                },
                Inst::Add { dst, lhs, rhs } => {
                    emit_binop(&mut out, 0x8B00_0000, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::Sub { dst, lhs, rhs } => {
                    emit_binop(&mut out, 0xCB00_0000, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::Mul { dst, lhs, rhs } => {
                    emit_binop(&mut out, 0x9B00_7C00, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::Div { dst, lhs, rhs } => {
                    emit_binop(&mut out, 0x9AC0_0C00, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::Mod { dst, lhs, rhs } => {
                    let lh = ensure_reg(&mut out, loc(lhs), 9);
                    let rh = ensure_reg(&mut out, loc(rhs), 10);
                    let d = match loc(dst) {
                        VRegLoc::Reg(r) => r,
                        VRegLoc::StackOffset(_) => 9,
                    };
                    // x11 = sdiv(lh, rh)
                    emit_u32(
                        &mut out,
                        0x9AC0_0C00 | ((rh as u32) << 16) | ((lh as u32) << 5) | 11,
                    );
                    // d = msub(x11, rh, lh) = lh - x11 * rh
                    emit_u32(
                        &mut out,
                        0x9B00_8000
                            | ((rh as u32) << 16)
                            | ((lh as u32) << 10)
                            | (11u32 << 5)
                            | (d as u32),
                    );
                    if let VRegLoc::StackOffset(off) = loc(dst) {
                        str_sp(&mut out, 9, off);
                    }
                }
                Inst::BitAnd { dst, lhs, rhs } => {
                    emit_binop(&mut out, 0x8A00_0000, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::BitOr { dst, lhs, rhs } => {
                    emit_binop(&mut out, 0xAA00_0000, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::ShlImm { dst, src, shift } => {
                    let s = ensure_reg(&mut out, loc(src), 9);
                    let d = match loc(dst) {
                        VRegLoc::Reg(r) => r,
                        VRegLoc::StackOffset(_) => 9,
                    };
                    if shift > 0 {
                        let immr = (64 - shift) as u32;
                        let imms = (63 - shift) as u32;
                        emit_u32(
                            &mut out,
                            0xD340_0000
                                | (immr << 16)
                                | (imms << 10)
                                | ((s as u32) << 5)
                                | (d as u32),
                        );
                    } else {
                        mov_reg(&mut out, d, s);
                    }
                    if let VRegLoc::StackOffset(off) = loc(dst) {
                        str_sp(&mut out, 9, off);
                    }
                }
                Inst::SarImm { dst, src, shift } => {
                    let s = ensure_reg(&mut out, loc(src), 9);
                    let d = match loc(dst) {
                        VRegLoc::Reg(r) => r,
                        VRegLoc::StackOffset(_) => 9,
                    };
                    if shift > 0 {
                        emit_u32(
                            &mut out,
                            0x9340_FC00 | ((shift as u32) << 16) | ((s as u32) << 5) | (d as u32),
                        );
                    } else {
                        mov_reg(&mut out, d, s);
                    }
                    if let VRegLoc::StackOffset(off) = loc(dst) {
                        str_sp(&mut out, 9, off);
                    }
                }
                Inst::GuardTagEq {
                    src,
                    mask,
                    expected,
                } => {
                    has_guards = true;
                    let s = ensure_reg(&mut out, loc(src), 9);
                    if mask.count_ones() == 1 && (expected == 0 || expected == mask) {
                        let bit = mask.trailing_zeros() as u8;
                        let is_tbnz = expected == 0;
                        let pos = out.len();
                        emit_u32(&mut out, 0);
                        fixups.push(Fixup::TbDeopt {
                            pos,
                            reg: s,
                            bit,
                            is_tbnz,
                        });
                    } else {
                        mov_imm64(&mut out, 10, mask);
                        emit_u32(&mut out, 0x8A0A_0009 | ((s as u32) << 5)); // and x9, s, x10
                        mov_imm64(&mut out, 10, expected);
                        emit_u32(&mut out, 0xEB0A_013F); // cmp x9, x10
                        let pos = out.len();
                        emit_u32(&mut out, 0);
                        fixups.push(Fixup::BDeopt { pos, cond: COND_NE });
                    }
                }
                Inst::GuardEq { lhs, rhs } => {
                    has_guards = true;
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    let pos = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::BDeopt { pos, cond: COND_NE });
                }
                Inst::GuardNotEq { lhs, rhs } => {
                    has_guards = true;
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    let pos = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::BDeopt { pos, cond: COND_EQ });
                }
                Inst::Label(l) => {
                    labels[l.0 as usize] = out.len();
                }
                Inst::Jump { target } => {
                    let pos = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::BUncond { pos, target });
                }
                Inst::BranchLt {
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    let pos_true = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::BCond {
                        pos: pos_true,
                        cond: COND_LT,
                        target: if_true,
                    });
                    let pos_false = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::BUncond {
                        pos: pos_false,
                        target: if_false,
                    });
                }
                Inst::BranchEq {
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    let pos_true = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::BCond {
                        pos: pos_true,
                        cond: COND_EQ,
                        target: if_true,
                    });
                    let pos_false = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::BUncond {
                        pos: pos_false,
                        target: if_false,
                    });
                }
                Inst::Select {
                    dst,
                    cond,
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    let t_reg = ensure_reg(&mut out, loc(if_true), 9);
                    let f_reg = ensure_reg(&mut out, loc(if_false), 10);
                    let d_reg = match loc(dst) {
                        VRegLoc::Reg(r) => r,
                        VRegLoc::StackOffset(_) => 9,
                    };
                    let cc: u32 = match cond {
                        SelectCond::Eq => 0x0,
                        SelectCond::Ne => 0x1,
                        SelectCond::Lt => 0xB,
                        SelectCond::Ult => 0x3,
                    };
                    emit_u32(
                        &mut out,
                        0x9A80_0000
                            | ((f_reg as u32) << 16)
                            | (cc << 12)
                            | ((t_reg as u32) << 5)
                            | (d_reg as u32),
                    );
                    if let VRegLoc::StackOffset(off) = loc(dst) {
                        str_sp(&mut out, 9, off);
                    }
                }
                Inst::CallHelper {
                    dst,
                    helper_idx,
                    arg0,
                    arg1,
                } => {
                    mov_reg(&mut out, 0, 28); // ctx
                    match loc(arg0) {
                        VRegLoc::Reg(r) => mov_reg(&mut out, 1, r),
                        VRegLoc::StackOffset(off) => ldr_sp(&mut out, 1, off),
                    }
                    match loc(arg1) {
                        VRegLoc::Reg(r) => mov_reg(&mut out, 2, r),
                        VRegLoc::StackOffset(off) => ldr_sp(&mut out, 2, off),
                    }
                    ldr_base(&mut out, 9, 28, 8); // x9 = ctx->rt_helpers
                    if (helper_idx as usize) < 4096 {
                        ldr_base(&mut out, 11, 9, (helper_idx as usize) * 8);
                    } else {
                        mov_imm64(&mut out, 10, (helper_idx as u64) * 8);
                        emit_u32(&mut out, 0x8B0A_0129); // add x9, x9, x10
                        ldr_base(&mut out, 11, 9, 0); // x11 = *(x9)
                    }
                    emit_u32(&mut out, 0xD63F_0160); // blr x11
                    store_loc(&mut out, 0, loc(dst));
                }
                Inst::CallSlot {
                    dst,
                    slot_id,
                    arg0,
                    arg1,
                } => {
                    mov_reg(&mut out, 0, 28); // ctx
                    match loc(arg0) {
                        VRegLoc::Reg(r) => mov_reg(&mut out, 1, r),
                        VRegLoc::StackOffset(off) => ldr_sp(&mut out, 1, off),
                    }
                    match loc(arg1) {
                        VRegLoc::Reg(r) => mov_reg(&mut out, 2, r),
                        VRegLoc::StackOffset(off) => ldr_sp(&mut out, 2, off),
                    }
                    ldr_base(&mut out, 9, 28, 0); // x9 = ctx->dispatch_base
                    if (slot_id as usize) < 4096 {
                        ldr_base(&mut out, 11, 9, (slot_id as usize) * 8);
                    } else {
                        mov_imm64(&mut out, 10, (slot_id as u64) * 8);
                        emit_u32(&mut out, 0x8B0A_0129); // add x9, x9, x10
                        ldr_base(&mut out, 11, 9, 0); // x11 = *(x9)
                    }
                    emit_u32(&mut out, 0xD63F_0160); // blr x11
                    store_loc(&mut out, 0, loc(dst));
                }
                Inst::Reduce { cost } => {
                    has_guards = true;
                    ldr_base(&mut out, 10, 28, 56); // x10 = ctx->reductions
                    emit_u32(&mut out, 0xF100_014A | (((cost as u32) & 0xFFF) << 10)); // subs x10, x10, #cost
                    str_base(&mut out, 10, 28, 56);
                    let skip_pos = out.len();
                    emit_u32(&mut out, 0);
                    // Slow path: ctx->yield_trampoline(ctx, 0, 0)
                    mov_reg(&mut out, 0, 28);
                    mov_imm64(&mut out, 1, 0);
                    mov_imm64(&mut out, 2, 0);
                    ldr_base(&mut out, 11, 28, 64);
                    emit_u32(&mut out, 0xD63F_0160); // blr x11
                    let abort_pos = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::CbnzDeopt {
                        pos: abort_pos,
                        reg: 0,
                    });
                    let after_slow = out.len();
                    let delta = (after_slow as isize - skip_pos as isize) / 4;
                    patch_u32(
                        &mut out,
                        skip_pos,
                        0x5400_0000 | (((delta as i32 as u32) & 0x7_FFFF) << 5) | 0xC, // b.gt
                    );
                }
                Inst::Ret { src } => {
                    match loc(src) {
                        VRegLoc::Reg(r) => mov_reg(&mut out, 0, r),
                        VRegLoc::StackOffset(off) => ldr_sp(&mut out, 0, off),
                    }
                    emit_epilogue(&mut out, frame_bytes, &plan.saved_regs);
                }
            }
        }

        let deopt_off = out.len();
        if has_guards {
            mov_reg(&mut out, 0, 28); // ctx
            ldr_sp(&mut out, 1, 8); // orig_a
            ldr_sp(&mut out, 2, 16); // orig_b
            ldr_base(&mut out, 11, 28, 32); // ctx->deopt_trampoline (offset 0x20)
            emit_u32(&mut out, 0xD63F_0160); // blr x11
            emit_epilogue(&mut out, frame_bytes, &plan.saved_regs);
        }

        for f in fixups {
            match f {
                Fixup::BCond { pos, cond, target } => {
                    let delta = (labels[target.0 as usize] as isize - pos as isize) / 4;
                    patch_u32(
                        &mut out,
                        pos,
                        0x5400_0000 | (((delta as i32 as u32) & 0x7_FFFF) << 5) | (cond as u32),
                    );
                }
                Fixup::BUncond { pos, target } => {
                    let delta = (labels[target.0 as usize] as isize - pos as isize) / 4;
                    patch_u32(
                        &mut out,
                        pos,
                        0x1400_0000 | ((delta as i32 as u32) & 0x03FF_FFFF),
                    );
                }
                Fixup::BDeopt { pos, cond } => {
                    let delta = (deopt_off as isize - pos as isize) / 4;
                    patch_u32(
                        &mut out,
                        pos,
                        0x5400_0000 | (((delta as i32 as u32) & 0x7_FFFF) << 5) | (cond as u32),
                    );
                }
                Fixup::TbDeopt {
                    pos,
                    reg,
                    bit,
                    is_tbnz,
                } => {
                    let delta = (deopt_off as isize - pos as isize) / 4;
                    let b5 = ((bit as u32) >> 5) & 1;
                    let b40 = (bit as u32) & 0x1F;
                    let op = if is_tbnz { 1u32 } else { 0u32 };
                    let imm14 = (delta as i32 as u32) & 0x3FFF;
                    patch_u32(
                        &mut out,
                        pos,
                        0x3600_0000
                            | (b5 << 31)
                            | (op << 24)
                            | (b40 << 19)
                            | (imm14 << 5)
                            | (reg as u32),
                    );
                }
                Fixup::CbnzDeopt { pos, reg } => {
                    let delta = (deopt_off as isize - pos as isize) / 4;
                    patch_u32(
                        &mut out,
                        pos,
                        0xB500_0000 | (((delta as i32 as u32) & 0x7_FFFF) << 5) | (reg as u32),
                    );
                }
            }
        }

        out
    }
}

mod x86_64 {
    use super::*;

    enum Fixup {
        Jcc { pos: usize, target: LabelId },
        Jmp { pos: usize, target: LabelId },
        JneDeopt { pos: usize },
    }

    fn rex(r: u8, x: u8, b: u8) -> u8 {
        0x48 | (if r >= 8 { 4 } else { 0 })
            | (if x >= 8 { 2 } else { 0 })
            | (if b >= 8 { 1 } else { 0 })
    }

    fn modrm_reg(r: u8, b: u8) -> u8 {
        0xC0 | ((r & 7) << 3) | (b & 7)
    }

    fn mov_reg(out: &mut Vec<u8>, dst: u8, src: u8) {
        if dst != src {
            out.extend_from_slice(&[rex(src, 0, dst), 0x89, modrm_reg(src, dst)]);
        }
    }

    fn load_sp(out: &mut Vec<u8>, dst_reg: u8, disp: usize) {
        out.extend_from_slice(&[rex(dst_reg, 0, 0), 0x8B, 0x84 | ((dst_reg & 7) << 3), 0x24]);
        out.extend_from_slice(&(disp as u32).to_le_bytes());
    }

    fn store_sp(out: &mut Vec<u8>, src_reg: u8, disp: usize) {
        out.extend_from_slice(&[rex(src_reg, 0, 0), 0x89, 0x84 | ((src_reg & 7) << 3), 0x24]);
        out.extend_from_slice(&(disp as u32).to_le_bytes());
    }

    fn movabs_reg(out: &mut Vec<u8>, reg: u8, imm: u64) {
        out.extend_from_slice(&[rex(0, 0, reg), 0xB8 + (reg & 7)]);
        out.extend_from_slice(&imm.to_le_bytes());
    }

    fn load_to_reg(out: &mut Vec<u8>, loc: VRegLoc, scratch: u8) -> u8 {
        match loc {
            VRegLoc::Reg(r) => r,
            VRegLoc::StackOffset(off) => {
                load_sp(out, scratch, off);
                scratch
            }
        }
    }

    fn move_loc_to_reg(out: &mut Vec<u8>, loc: VRegLoc, dst_reg: u8) {
        match loc {
            VRegLoc::Reg(r) => mov_reg(out, dst_reg, r),
            VRegLoc::StackOffset(off) => load_sp(out, dst_reg, off),
        }
    }

    fn store_reg_to_loc(out: &mut Vec<u8>, src_reg: u8, dst: VRegLoc) {
        match dst {
            VRegLoc::Reg(r) => mov_reg(out, r, src_reg),
            VRegLoc::StackOffset(off) => store_sp(out, src_reg, off),
        }
    }

    fn emit_alu_op(out: &mut Vec<u8>, opc: u8, dst: VRegLoc, lhs: VRegLoc, rhs: VRegLoc) {
        move_loc_to_reg(out, lhs, 0); // rax = lhs
        let rh = load_to_reg(out, rhs, 1); // rh != rax (0)
        out.extend_from_slice(&[rex(rh, 0, 0), opc, modrm_reg(rh, 0)]);
        store_reg_to_loc(out, 0, dst);
    }

    fn emit_mul(out: &mut Vec<u8>, dst: VRegLoc, lhs: VRegLoc, rhs: VRegLoc) {
        move_loc_to_reg(out, lhs, 0); // rax = lhs
        let rh = load_to_reg(out, rhs, 1);
        out.extend_from_slice(&[rex(0, 0, rh), 0x0F, 0xAF, modrm_reg(0, rh)]);
        store_reg_to_loc(out, 0, dst);
    }

    fn emit_div_mod(out: &mut Vec<u8>, is_mod: bool, dst: VRegLoc, lhs: VRegLoc, rhs: VRegLoc) {
        move_loc_to_reg(out, lhs, 0); // rax = lhs
        let rh = load_to_reg(out, rhs, 1); // rcx if spilled
        out.extend_from_slice(&[0x48, 0x99]); // cqo
        out.extend_from_slice(&[rex(0, 0, rh), 0xF7, modrm_reg(7, rh)]); // idiv rh
        store_reg_to_loc(out, if is_mod { 2 } else { 0 }, dst);
    }

    fn emit_cmp(out: &mut Vec<u8>, lhs: VRegLoc, rhs: VRegLoc) {
        let lh = load_to_reg(out, lhs, 0);
        let rh = load_to_reg(out, rhs, 1);
        out.extend_from_slice(&[rex(rh, 0, lh), 0x39, modrm_reg(rh, lh)]);
    }

    fn emit_epilogue(out: &mut Vec<u8>, frame_bytes: usize, saved_regs: &[u8]) {
        for (i, &reg) in saved_regs.iter().enumerate() {
            load_sp(out, reg, (3 + i) * 8);
        }
        out.extend_from_slice(&[0x48, 0x81, 0xC4]); // add rsp, imm32
        out.extend_from_slice(&(frame_bytes as u32).to_le_bytes());
        out.push(0x5D); // pop rbp
        out.push(0xC3); // ret
    }

    pub fn compile(func: &IrFunction, phys_pool: &[u8]) -> Vec<u8> {
        let plan = allocate_registers(func, phys_pool);
        let frame_bytes = plan.frame_bytes;
        let loc = |v: VReg| plan.locs[v.0 as usize];
        let mut out = Vec::with_capacity(func.insts.len() * 20);
        let mut labels = vec![0usize; func.num_labels as usize];
        let mut fixups = Vec::new();
        let mut has_guards = false;

        // Prologue: push rbp; mov rbp, rsp; sub rsp, frame_bytes
        out.extend_from_slice(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x81, 0xEC]);
        out.extend_from_slice(&(frame_bytes as u32).to_le_bytes());
        out.extend_from_slice(&[0x48, 0x89, 0xBC, 0x24, 0, 0, 0, 0]); // rdi -> [rsp+0]
        out.extend_from_slice(&[0x48, 0x89, 0xB4, 0x24, 8, 0, 0, 0]); // rsi -> [rsp+8]
        out.extend_from_slice(&[0x48, 0x89, 0x94, 0x24, 16, 0, 0, 0]); // rdx -> [rsp+16]
        for (i, &reg) in plan.saved_regs.iter().enumerate() {
            store_sp(&mut out, reg, (3 + i) * 8);
        }

        for inst in &func.insts {
            match *inst {
                Inst::Param { dst, index } => {
                    if index == 2 {
                        load_sp(&mut out, 0, 0); // rax = ctx
                        out.extend_from_slice(&[0x48, 0x8B, 0x40, 40]); // mov rax, [rax + 40]
                        store_reg_to_loc(&mut out, 0, loc(dst));
                    } else {
                        let src_off = if index == 0 { 8 } else { 16 };
                        match loc(dst) {
                            VRegLoc::Reg(r) => load_sp(&mut out, r, src_off),
                            VRegLoc::StackOffset(off) => {
                                load_sp(&mut out, 0, src_off);
                                store_sp(&mut out, 0, off);
                            }
                        }
                    }
                }
                Inst::ConstI64 { dst, imm } => match loc(dst) {
                    VRegLoc::Reg(r) => movabs_reg(&mut out, r, imm as u64),
                    VRegLoc::StackOffset(off) => {
                        movabs_reg(&mut out, 0, imm as u64);
                        store_sp(&mut out, 0, off);
                    }
                },
                Inst::Mov { dst, src } => match (loc(dst), loc(src)) {
                    (VRegLoc::Reg(d), VRegLoc::Reg(s)) => mov_reg(&mut out, d, s),
                    (VRegLoc::Reg(d), VRegLoc::StackOffset(off)) => load_sp(&mut out, d, off),
                    (VRegLoc::StackOffset(off), VRegLoc::Reg(s)) => store_sp(&mut out, s, off),
                    (VRegLoc::StackOffset(doff), VRegLoc::StackOffset(soff)) => {
                        load_sp(&mut out, 0, soff);
                        store_sp(&mut out, 0, doff);
                    }
                },
                Inst::Add { dst, lhs, rhs } => {
                    emit_alu_op(&mut out, 0x01, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::Sub { dst, lhs, rhs } => {
                    emit_alu_op(&mut out, 0x29, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::Mul { dst, lhs, rhs } => {
                    emit_mul(&mut out, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::Div { dst, lhs, rhs } => {
                    emit_div_mod(&mut out, false, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::Mod { dst, lhs, rhs } => {
                    emit_div_mod(&mut out, true, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::BitAnd { dst, lhs, rhs } => {
                    emit_alu_op(&mut out, 0x21, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::BitOr { dst, lhs, rhs } => {
                    emit_alu_op(&mut out, 0x09, loc(dst), loc(lhs), loc(rhs));
                }
                Inst::ShlImm { dst, src, shift } => {
                    if let (VRegLoc::Reg(d), VRegLoc::Reg(s)) = (loc(dst), loc(src)) {
                        mov_reg(&mut out, d, s);
                        if shift > 0 {
                            out.extend_from_slice(&[rex(0, 0, d), 0xC1, 0xE0 | (d & 7), shift]);
                        }
                    } else {
                        move_loc_to_reg(&mut out, loc(src), 0);
                        if shift > 0 {
                            out.extend_from_slice(&[0x48, 0xC1, 0xE0, shift]);
                        }
                        store_reg_to_loc(&mut out, 0, loc(dst));
                    }
                }
                Inst::SarImm { dst, src, shift } => {
                    if let (VRegLoc::Reg(d), VRegLoc::Reg(s)) = (loc(dst), loc(src)) {
                        mov_reg(&mut out, d, s);
                        if shift > 0 {
                            out.extend_from_slice(&[rex(0, 0, d), 0xC1, 0xF8 | (d & 7), shift]);
                        }
                    } else {
                        move_loc_to_reg(&mut out, loc(src), 0);
                        if shift > 0 {
                            out.extend_from_slice(&[0x48, 0xC1, 0xF8, shift]);
                        }
                        store_reg_to_loc(&mut out, 0, loc(dst));
                    }
                }
                Inst::GuardTagEq {
                    src,
                    mask,
                    expected,
                } => {
                    has_guards = true;
                    move_loc_to_reg(&mut out, loc(src), 0);
                    movabs_reg(&mut out, 1, mask);
                    out.extend_from_slice(&[0x48, 0x21, 0xC8]); // and rax, rcx
                    movabs_reg(&mut out, 1, expected);
                    out.extend_from_slice(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
                    out.extend_from_slice(&[0x0F, 0x85]); // jne rel32
                    let pos = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::JneDeopt { pos });
                }
                Inst::GuardEq { lhs, rhs } => {
                    has_guards = true;
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    out.extend_from_slice(&[0x0F, 0x85]); // jne rel32
                    let pos = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::JneDeopt { pos });
                }
                Inst::GuardNotEq { lhs, rhs } => {
                    has_guards = true;
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    out.extend_from_slice(&[0x0F, 0x84]); // je rel32
                    let pos = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::JneDeopt { pos });
                }
                Inst::Label(l) => {
                    labels[l.0 as usize] = out.len();
                }
                Inst::Jump { target } => {
                    out.push(0xE9);
                    let pos = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::Jmp { pos, target });
                }
                Inst::BranchLt {
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    out.extend_from_slice(&[0x0F, 0x8C]); // jl rel32
                    let pos_true = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::Jcc {
                        pos: pos_true,
                        target: if_true,
                    });
                    out.push(0xE9);
                    let pos_false = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::Jmp {
                        pos: pos_false,
                        target: if_false,
                    });
                }
                Inst::BranchEq {
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    out.extend_from_slice(&[0x0F, 0x84]); // je rel32
                    let pos_true = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::Jcc {
                        pos: pos_true,
                        target: if_true,
                    });
                    out.push(0xE9);
                    let pos_false = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::Jmp {
                        pos: pos_false,
                        target: if_false,
                    });
                }
                Inst::Select {
                    dst,
                    cond,
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    emit_cmp(&mut out, loc(lhs), loc(rhs));
                    move_loc_to_reg(&mut out, loc(if_false), 0); // rax = if_false (mov preserves EFLAGS)
                    let tr = load_to_reg(&mut out, loc(if_true), 1);
                    let opc: u8 = match cond {
                        SelectCond::Eq => 0x44,
                        SelectCond::Ne => 0x45,
                        SelectCond::Lt => 0x4C,
                        SelectCond::Ult => 0x42,
                    };
                    out.extend_from_slice(&[rex(0, 0, tr), 0x0F, opc, modrm_reg(0, tr)]);
                    store_reg_to_loc(&mut out, 0, loc(dst));
                }
                Inst::CallHelper {
                    dst,
                    helper_idx,
                    arg0,
                    arg1,
                } => {
                    out.extend_from_slice(&[0x48, 0x8B, 0xBC, 0x24, 0, 0, 0, 0]); // rdi = ctx
                    out.extend_from_slice(&[0x48, 0x8B, 0x47, 0x08]); // rax = ctx->rt_helpers
                    out.extend_from_slice(&[0x4C, 0x8B, 0x98]); // mov r11, [rax + disp32]
                    out.extend_from_slice(&((helper_idx as u32) * 8).to_le_bytes());
                    move_loc_to_reg(&mut out, loc(arg0), 6); // rsi = arg0
                    move_loc_to_reg(&mut out, loc(arg1), 2); // rdx = arg1
                    out.extend_from_slice(&[0x41, 0xFF, 0xD3]); // call *r11
                    store_reg_to_loc(&mut out, 0, loc(dst));
                }
                Inst::CallSlot {
                    dst,
                    slot_id,
                    arg0,
                    arg1,
                } => {
                    out.extend_from_slice(&[0x48, 0x8B, 0xBC, 0x24, 0, 0, 0, 0]); // rdi = ctx
                    out.extend_from_slice(&[0x48, 0x8B, 0x07]); // rax = ctx->dispatch_base
                    out.extend_from_slice(&[0x4C, 0x8B, 0x98]); // mov r11, [rax + disp32]
                    out.extend_from_slice(&(slot_id * 8).to_le_bytes());
                    move_loc_to_reg(&mut out, loc(arg0), 6); // rsi = arg0
                    move_loc_to_reg(&mut out, loc(arg1), 2); // rdx = arg1
                    out.extend_from_slice(&[0x41, 0xFF, 0xD3]); // call *r11
                    store_reg_to_loc(&mut out, 0, loc(dst));
                }
                Inst::Reduce { cost } => {
                    has_guards = true;
                    load_sp(&mut out, 0, 0); // rax = ctx
                    out.extend_from_slice(&[0x48, 0x81, 0x68, 56]); // sub qword ptr [rax + 56], imm32
                    out.extend_from_slice(&(cost as u32).to_le_bytes());
                    out.push(0x7F); // jg rel8
                    let skip_pos = out.len();
                    out.push(0);
                    // Slow path: ctx->yield_trampoline(ctx, 0, 0)
                    out.extend_from_slice(&[0x48, 0x89, 0xC7]); // mov rdi, rax
                    out.extend_from_slice(&[0x31, 0xF6]); // xor esi, esi
                    out.extend_from_slice(&[0x31, 0xD2]); // xor edx, edx
                    out.extend_from_slice(&[0x4C, 0x8B, 0x58, 64]); // mov r11, [rax + 64]
                    out.extend_from_slice(&[0x41, 0xFF, 0xD3]); // call *r11
                    out.extend_from_slice(&[0x48, 0x85, 0xC0]); // test rax, rax
                    out.extend_from_slice(&[0x0F, 0x85]); // jne rel32
                    let abort_pos = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::JneDeopt { pos: abort_pos });
                    out[skip_pos] = (out.len() - (skip_pos + 1)) as u8;
                }
                Inst::Ret { src } => {
                    move_loc_to_reg(&mut out, loc(src), 0); // rax = src
                    emit_epilogue(&mut out, frame_bytes, &plan.saved_regs);
                }
            }
        }

        let deopt_off = out.len();
        if has_guards {
            out.extend_from_slice(&[0x48, 0x8B, 0xBC, 0x24, 0, 0, 0, 0]); // rdi = ctx
            out.extend_from_slice(&[0x48, 0x8B, 0xB4, 0x24, 8, 0, 0, 0]); // rsi = orig_a
            out.extend_from_slice(&[0x48, 0x8B, 0x94, 0x24, 16, 0, 0, 0]); // rdx = orig_b
            out.extend_from_slice(&[0x4C, 0x8B, 0x5F, 0x20]); // mov r11, [rdi + 0x20]
            out.extend_from_slice(&[0x41, 0xFF, 0xD3]); // call *r11
            emit_epilogue(&mut out, frame_bytes, &plan.saved_regs);
        }

        for f in fixups {
            let (pos, target_off) = match f {
                Fixup::Jcc { pos, target } | Fixup::Jmp { pos, target } => {
                    (pos, labels[target.0 as usize])
                }
                Fixup::JneDeopt { pos } => (pos, deopt_off),
            };
            let rel32 = (target_off as isize - (pos as isize + 4)) as i32;
            out[pos..pos + 4].copy_from_slice(&rel32.to_le_bytes());
        }

        out
    }
}

pub fn compile_aarch64(func: &IrFunction) -> Result<Vec<u8>, IrError> {
    func.validate()?;
    Ok(aarch64::compile(func, AARCH64_CALLEE_SAVED))
}

pub fn compile_aarch64_spilled(func: &IrFunction) -> Result<Vec<u8>, IrError> {
    func.validate()?;
    Ok(aarch64::compile(func, &[]))
}

pub fn compile_x86_64(func: &IrFunction) -> Result<Vec<u8>, IrError> {
    func.validate()?;
    Ok(x86_64::compile(func, X86_64_CALLEE_SAVED))
}

pub fn compile_host(func: &IrFunction) -> Result<Vec<u8>, IrError> {
    #[cfg(target_arch = "aarch64")]
    return compile_aarch64(func);
    #[cfg(target_arch = "x86_64")]
    return compile_x86_64(func);
}
