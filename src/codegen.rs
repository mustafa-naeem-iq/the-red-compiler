use crate::ir::{Inst, IrError, IrFunction, LabelId, VReg};

fn vreg_sp_offset(v: VReg) -> usize {
    (3 + v.0 as usize) * 8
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

    fn emit_epilogue(out: &mut Vec<u8>, frame_bytes: usize) {
        emit_u32(out, 0x9100_03FF | ((frame_bytes as u32) << 10)); // add sp, sp, #frame
        emit_u32(out, 0xA8C1_7BFD); // ldp x29, x30, [sp], #16
        emit_u32(out, 0xD65F_03C0); // ret
    }

    pub fn compile(func: &IrFunction) -> Vec<u8> {
        let frame_bytes = func.frame_bytes();
        let mut out = Vec::with_capacity(func.insts.len() * 24);
        let mut labels = vec![0usize; func.num_labels as usize];
        let mut fixups = Vec::new();
        let mut has_guards = false;

        // Prologue: stp x29, x30, [sp, #-16]!; mov x29, sp; sub sp, sp, #frame
        emit_u32(&mut out, 0xA9BF_7BFD);
        emit_u32(&mut out, 0x9100_03FD);
        emit_u32(&mut out, 0xD100_03FF | ((frame_bytes as u32) << 10));
        str_sp(&mut out, 0, 0);
        str_sp(&mut out, 1, 8);
        str_sp(&mut out, 2, 16);

        for inst in &func.insts {
            match *inst {
                Inst::Param { dst, index } => {
                    let src_off = if index == 0 { 8 } else { 16 };
                    ldr_sp(&mut out, 9, src_off);
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::ConstI64 { dst, imm } => {
                    mov_imm64(&mut out, 9, imm as u64);
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::Mov { dst, src } => {
                    ldr_sp(&mut out, 9, vreg_sp_offset(src));
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::Add { dst, lhs, rhs } => {
                    ldr_sp(&mut out, 9, vreg_sp_offset(lhs));
                    ldr_sp(&mut out, 10, vreg_sp_offset(rhs));
                    emit_u32(&mut out, 0x8B0A_0129);
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::Sub { dst, lhs, rhs } => {
                    ldr_sp(&mut out, 9, vreg_sp_offset(lhs));
                    ldr_sp(&mut out, 10, vreg_sp_offset(rhs));
                    emit_u32(&mut out, 0xCB0A_0129);
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::Mul { dst, lhs, rhs } => {
                    ldr_sp(&mut out, 9, vreg_sp_offset(lhs));
                    ldr_sp(&mut out, 10, vreg_sp_offset(rhs));
                    emit_u32(&mut out, 0x9B0A_7D29);
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::BitAnd { dst, lhs, rhs } => {
                    ldr_sp(&mut out, 9, vreg_sp_offset(lhs));
                    ldr_sp(&mut out, 10, vreg_sp_offset(rhs));
                    emit_u32(&mut out, 0x8A0A_0129);
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::BitOr { dst, lhs, rhs } => {
                    ldr_sp(&mut out, 9, vreg_sp_offset(lhs));
                    ldr_sp(&mut out, 10, vreg_sp_offset(rhs));
                    emit_u32(&mut out, 0xAA0A_0129);
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::ShlImm { dst, src, shift } => {
                    ldr_sp(&mut out, 9, vreg_sp_offset(src));
                    if shift > 0 {
                        let immr = (64 - shift) as u32;
                        let imms = (63 - shift) as u32;
                        emit_u32(&mut out, 0xD340_0129 | (immr << 16) | (imms << 10));
                    }
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::SarImm { dst, src, shift } => {
                    ldr_sp(&mut out, 9, vreg_sp_offset(src));
                    if shift > 0 {
                        emit_u32(&mut out, 0x9340_FD29 | ((shift as u32) << 16));
                    }
                    str_sp(&mut out, 9, vreg_sp_offset(dst));
                }
                Inst::GuardTagEq {
                    src,
                    mask,
                    expected,
                } => {
                    has_guards = true;
                    ldr_sp(&mut out, 9, vreg_sp_offset(src));
                    mov_imm64(&mut out, 10, mask);
                    emit_u32(&mut out, 0x8A0A_0129); // and x9, x9, x10
                    mov_imm64(&mut out, 10, expected);
                    emit_u32(&mut out, 0xEB0A_013F); // cmp x9, x10
                    let pos = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::BDeopt { pos, cond: COND_NE });
                }
                Inst::GuardEq { lhs, rhs } => {
                    has_guards = true;
                    ldr_sp(&mut out, 9, vreg_sp_offset(lhs));
                    ldr_sp(&mut out, 10, vreg_sp_offset(rhs));
                    emit_u32(&mut out, 0xEB0A_013F); // cmp x9, x10
                    let pos = out.len();
                    emit_u32(&mut out, 0);
                    fixups.push(Fixup::BDeopt { pos, cond: COND_NE });
                }
                Inst::GuardNotEq { lhs, rhs } => {
                    has_guards = true;
                    ldr_sp(&mut out, 9, vreg_sp_offset(lhs));
                    ldr_sp(&mut out, 10, vreg_sp_offset(rhs));
                    emit_u32(&mut out, 0xEB0A_013F); // cmp x9, x10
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
                    ldr_sp(&mut out, 9, vreg_sp_offset(lhs));
                    ldr_sp(&mut out, 10, vreg_sp_offset(rhs));
                    emit_u32(&mut out, 0xEB0A_013F);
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
                    ldr_sp(&mut out, 9, vreg_sp_offset(lhs));
                    ldr_sp(&mut out, 10, vreg_sp_offset(rhs));
                    emit_u32(&mut out, 0xEB0A_013F);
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
                Inst::CallHelper {
                    dst,
                    helper_idx,
                    arg0,
                    arg1,
                } => {
                    ldr_sp(&mut out, 0, 0); // ctx
                    ldr_sp(&mut out, 1, vreg_sp_offset(arg0));
                    ldr_sp(&mut out, 2, vreg_sp_offset(arg1));
                    ldr_base(&mut out, 9, 0, 8); // x9 = ctx->rt_helpers
                    mov_imm64(&mut out, 10, (helper_idx as u64) * 8);
                    emit_u32(&mut out, 0x8B0A_0129); // add x9, x9, x10
                    ldr_base(&mut out, 11, 9, 0); // x11 = *(x9)
                    emit_u32(&mut out, 0xD63F_0160); // blr x11
                    str_sp(&mut out, 0, vreg_sp_offset(dst));
                }
                Inst::CallSlot {
                    dst,
                    slot_id,
                    arg0,
                    arg1,
                } => {
                    ldr_sp(&mut out, 0, 0); // ctx
                    ldr_sp(&mut out, 1, vreg_sp_offset(arg0));
                    ldr_sp(&mut out, 2, vreg_sp_offset(arg1));
                    ldr_base(&mut out, 9, 0, 0); // x9 = ctx->dispatch_base
                    mov_imm64(&mut out, 10, (slot_id as u64) * 8);
                    emit_u32(&mut out, 0x8B0A_0129); // add x9, x9, x10
                    ldr_base(&mut out, 11, 9, 0); // x11 = *(x9)
                    emit_u32(&mut out, 0xD63F_0160); // blr x11
                    str_sp(&mut out, 0, vreg_sp_offset(dst));
                }
                Inst::Ret { src } => {
                    ldr_sp(&mut out, 0, vreg_sp_offset(src));
                    emit_epilogue(&mut out, frame_bytes);
                }
            }
        }

        let deopt_off = out.len();
        if has_guards {
            ldr_sp(&mut out, 0, 0); // ctx
            ldr_sp(&mut out, 1, 8); // orig_a
            ldr_sp(&mut out, 2, 16); // orig_b
            ldr_base(&mut out, 11, 0, 32); // ctx->deopt_trampoline (offset 0x20)
            emit_u32(&mut out, 0xD63F_0160); // blr x11
            emit_epilogue(&mut out, frame_bytes);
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

    fn load_rax(out: &mut Vec<u8>, disp: usize) {
        out.extend_from_slice(&[0x48, 0x8B, 0x84, 0x24]);
        out.extend_from_slice(&(disp as u32).to_le_bytes());
    }

    fn load_rcx(out: &mut Vec<u8>, disp: usize) {
        out.extend_from_slice(&[0x48, 0x8B, 0x8C, 0x24]);
        out.extend_from_slice(&(disp as u32).to_le_bytes());
    }

    fn store_rax(out: &mut Vec<u8>, disp: usize) {
        out.extend_from_slice(&[0x48, 0x89, 0x84, 0x24]);
        out.extend_from_slice(&(disp as u32).to_le_bytes());
    }

    fn movabs_rax(out: &mut Vec<u8>, imm: u64) {
        out.extend_from_slice(&[0x48, 0xB8]);
        out.extend_from_slice(&imm.to_le_bytes());
    }

    fn movabs_rcx(out: &mut Vec<u8>, imm: u64) {
        out.extend_from_slice(&[0x48, 0xB9]);
        out.extend_from_slice(&imm.to_le_bytes());
    }

    fn emit_epilogue(out: &mut Vec<u8>, frame_bytes: usize) {
        out.extend_from_slice(&[0x48, 0x81, 0xC4]); // add rsp, imm32
        out.extend_from_slice(&(frame_bytes as u32).to_le_bytes());
        out.push(0x5D); // pop rbp
        out.push(0xC3); // ret
    }

    pub fn compile(func: &IrFunction) -> Vec<u8> {
        let frame_bytes = func.frame_bytes();
        let mut out = Vec::with_capacity(func.insts.len() * 24);
        let mut labels = vec![0usize; func.num_labels as usize];
        let mut fixups = Vec::new();
        let mut has_guards = false;

        // Prologue: push rbp; mov rbp, rsp; sub rsp, frame_bytes
        out.extend_from_slice(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x81, 0xEC]);
        out.extend_from_slice(&(frame_bytes as u32).to_le_bytes());
        out.extend_from_slice(&[0x48, 0x89, 0xBC, 0x24, 0, 0, 0, 0]); // rdi -> [rsp+0]
        out.extend_from_slice(&[0x48, 0x89, 0xB4, 0x24, 8, 0, 0, 0]); // rsi -> [rsp+8]
        out.extend_from_slice(&[0x48, 0x89, 0x94, 0x24, 16, 0, 0, 0]); // rdx -> [rsp+16]

        for inst in &func.insts {
            match *inst {
                Inst::Param { dst, index } => {
                    load_rax(&mut out, if index == 0 { 8 } else { 16 });
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::ConstI64 { dst, imm } => {
                    movabs_rax(&mut out, imm as u64);
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::Mov { dst, src } => {
                    load_rax(&mut out, vreg_sp_offset(src));
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::Add { dst, lhs, rhs } => {
                    load_rax(&mut out, vreg_sp_offset(lhs));
                    load_rcx(&mut out, vreg_sp_offset(rhs));
                    out.extend_from_slice(&[0x48, 0x01, 0xC8]); // add rax, rcx
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::Sub { dst, lhs, rhs } => {
                    load_rax(&mut out, vreg_sp_offset(lhs));
                    load_rcx(&mut out, vreg_sp_offset(rhs));
                    out.extend_from_slice(&[0x48, 0x29, 0xC8]); // sub rax, rcx
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::Mul { dst, lhs, rhs } => {
                    load_rax(&mut out, vreg_sp_offset(lhs));
                    load_rcx(&mut out, vreg_sp_offset(rhs));
                    out.extend_from_slice(&[0x48, 0x0F, 0xAF, 0xC1]); // imul rax, rcx
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::BitAnd { dst, lhs, rhs } => {
                    load_rax(&mut out, vreg_sp_offset(lhs));
                    load_rcx(&mut out, vreg_sp_offset(rhs));
                    out.extend_from_slice(&[0x48, 0x21, 0xC8]); // and rax, rcx
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::BitOr { dst, lhs, rhs } => {
                    load_rax(&mut out, vreg_sp_offset(lhs));
                    load_rcx(&mut out, vreg_sp_offset(rhs));
                    out.extend_from_slice(&[0x48, 0x09, 0xC8]); // or rax, rcx
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::ShlImm { dst, src, shift } => {
                    load_rax(&mut out, vreg_sp_offset(src));
                    if shift > 0 {
                        out.extend_from_slice(&[0x48, 0xC1, 0xE0, shift]);
                    }
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::SarImm { dst, src, shift } => {
                    load_rax(&mut out, vreg_sp_offset(src));
                    if shift > 0 {
                        out.extend_from_slice(&[0x48, 0xC1, 0xF8, shift]);
                    }
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::GuardTagEq {
                    src,
                    mask,
                    expected,
                } => {
                    has_guards = true;
                    load_rax(&mut out, vreg_sp_offset(src));
                    movabs_rcx(&mut out, mask);
                    out.extend_from_slice(&[0x48, 0x21, 0xC8]); // and rax, rcx
                    movabs_rcx(&mut out, expected);
                    out.extend_from_slice(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
                    out.extend_from_slice(&[0x0F, 0x85]); // jne rel32
                    let pos = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::JneDeopt { pos });
                }
                Inst::GuardEq { lhs, rhs } => {
                    has_guards = true;
                    load_rax(&mut out, vreg_sp_offset(lhs));
                    load_rcx(&mut out, vreg_sp_offset(rhs));
                    out.extend_from_slice(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
                    out.extend_from_slice(&[0x0F, 0x85]); // jne rel32
                    let pos = out.len();
                    out.extend_from_slice(&[0, 0, 0, 0]);
                    fixups.push(Fixup::JneDeopt { pos });
                }
                Inst::GuardNotEq { lhs, rhs } => {
                    has_guards = true;
                    load_rax(&mut out, vreg_sp_offset(lhs));
                    load_rcx(&mut out, vreg_sp_offset(rhs));
                    out.extend_from_slice(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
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
                    load_rax(&mut out, vreg_sp_offset(lhs));
                    load_rcx(&mut out, vreg_sp_offset(rhs));
                    out.extend_from_slice(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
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
                    load_rax(&mut out, vreg_sp_offset(lhs));
                    load_rcx(&mut out, vreg_sp_offset(rhs));
                    out.extend_from_slice(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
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
                    out.extend_from_slice(&[0x48, 0x8B, 0xB4, 0x24]); // rsi = arg0
                    out.extend_from_slice(&(vreg_sp_offset(arg0) as u32).to_le_bytes());
                    out.extend_from_slice(&[0x48, 0x8B, 0x94, 0x24]); // rdx = arg1
                    out.extend_from_slice(&(vreg_sp_offset(arg1) as u32).to_le_bytes());
                    out.extend_from_slice(&[0x41, 0xFF, 0xD3]); // call *r11
                    store_rax(&mut out, vreg_sp_offset(dst));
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
                    out.extend_from_slice(&[0x48, 0x8B, 0xB4, 0x24]); // rsi = arg0
                    out.extend_from_slice(&(vreg_sp_offset(arg0) as u32).to_le_bytes());
                    out.extend_from_slice(&[0x48, 0x8B, 0x94, 0x24]); // rdx = arg1
                    out.extend_from_slice(&(vreg_sp_offset(arg1) as u32).to_le_bytes());
                    out.extend_from_slice(&[0x41, 0xFF, 0xD3]); // call *r11
                    store_rax(&mut out, vreg_sp_offset(dst));
                }
                Inst::Ret { src } => {
                    load_rax(&mut out, vreg_sp_offset(src));
                    emit_epilogue(&mut out, frame_bytes);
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
            emit_epilogue(&mut out, frame_bytes);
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
    Ok(aarch64::compile(func))
}

pub fn compile_x86_64(func: &IrFunction) -> Result<Vec<u8>, IrError> {
    func.validate()?;
    Ok(x86_64::compile(func))
}

pub fn compile_host(func: &IrFunction) -> Result<Vec<u8>, IrError> {
    #[cfg(target_arch = "aarch64")]
    return compile_aarch64(func);
    #[cfg(target_arch = "x86_64")]
    return compile_x86_64(func);
}
