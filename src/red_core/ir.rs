#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VReg(pub u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LabelId(pub u16);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IrError {
    InvalidParamIndex(u8),
    InvalidVReg(VReg),
    InvalidShift(u8),
    InvalidReduceCost(u16),
    DuplicateLabel(LabelId),
    UnboundLabel(LabelId),
    EmptyFunction,
    TooManyFrameSlots,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectCond {
    Eq,
    Ne,
    Lt,
    Ult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inst {
    Param {
        dst: VReg,
        index: u8,
    },
    ConstI64 {
        dst: VReg,
        imm: i64,
    },
    Mov {
        dst: VReg,
        src: VReg,
    },
    Add {
        dst: VReg,
        lhs: VReg,
        rhs: VReg,
    },
    Sub {
        dst: VReg,
        lhs: VReg,
        rhs: VReg,
    },
    Mul {
        dst: VReg,
        lhs: VReg,
        rhs: VReg,
    },
    Div {
        dst: VReg,
        lhs: VReg,
        rhs: VReg,
    },
    Mod {
        dst: VReg,
        lhs: VReg,
        rhs: VReg,
    },
    BitAnd {
        dst: VReg,
        lhs: VReg,
        rhs: VReg,
    },
    BitOr {
        dst: VReg,
        lhs: VReg,
        rhs: VReg,
    },
    ShlImm {
        dst: VReg,
        src: VReg,
        shift: u8,
    },
    SarImm {
        dst: VReg,
        src: VReg,
        shift: u8,
    },
    GuardTagEq {
        src: VReg,
        mask: u64,
        expected: u64,
    },
    GuardEq {
        lhs: VReg,
        rhs: VReg,
    },
    GuardNotEq {
        lhs: VReg,
        rhs: VReg,
    },
    Label(LabelId),
    Jump {
        target: LabelId,
    },
    BranchLt {
        lhs: VReg,
        rhs: VReg,
        if_true: LabelId,
        if_false: LabelId,
    },
    BranchEq {
        lhs: VReg,
        rhs: VReg,
        if_true: LabelId,
        if_false: LabelId,
    },
    Select {
        dst: VReg,
        cond: SelectCond,
        lhs: VReg,
        rhs: VReg,
        if_true: VReg,
        if_false: VReg,
    },
    CallHelper {
        dst: VReg,
        helper_idx: u16,
        arg0: VReg,
        arg1: VReg,
    },
    CallSlot {
        dst: VReg,
        slot_id: u32,
        arg0: VReg,
        arg1: VReg,
    },
    Reduce {
        cost: u16,
    },
    Ret {
        src: VReg,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrFunction {
    pub num_vregs: u16,
    pub num_labels: u16,
    pub insts: Vec<Inst>,
}

pub const MAX_FRAME_BYTES: usize = 32_752;

impl IrFunction {
    pub fn frame_bytes(&self) -> usize {
        ((3 + self.num_vregs as usize) * 8 + 15) & !15
    }

    /// Produces a deterministic binary fingerprint of this function's lowered Red IR
    /// for per-function `SlotKey` hashing.
    pub fn fingerprint(&self) -> Vec<u8> {
        self.encode()
    }

    /// Lossless zero-dependency binary serialization of `IrFunction`.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.insts.len() * 16);
        out.extend_from_slice(&self.num_vregs.to_le_bytes());
        out.extend_from_slice(&self.num_labels.to_le_bytes());
        out.extend_from_slice(&(self.insts.len() as u32).to_le_bytes());
        for inst in &self.insts {
            match *inst {
                Inst::Param { dst, index } => {
                    out.push(1);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.push(index);
                }
                Inst::ConstI64 { dst, imm } => {
                    out.push(2);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&imm.to_le_bytes());
                }
                Inst::Mov { dst, src } => {
                    out.push(3);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&src.0.to_le_bytes());
                }
                Inst::Add { dst, lhs, rhs } => {
                    out.push(4);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                }
                Inst::Sub { dst, lhs, rhs } => {
                    out.push(5);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                }
                Inst::Mul { dst, lhs, rhs } => {
                    out.push(6);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                }
                Inst::Div { dst, lhs, rhs } => {
                    out.push(7);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                }
                Inst::Mod { dst, lhs, rhs } => {
                    out.push(8);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                }
                Inst::BitAnd { dst, lhs, rhs } => {
                    out.push(9);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                }
                Inst::BitOr { dst, lhs, rhs } => {
                    out.push(10);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                }
                Inst::ShlImm { dst, src, shift } => {
                    out.push(11);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&src.0.to_le_bytes());
                    out.push(shift);
                }
                Inst::SarImm { dst, src, shift } => {
                    out.push(12);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&src.0.to_le_bytes());
                    out.push(shift);
                }
                Inst::GuardTagEq {
                    src,
                    mask,
                    expected,
                } => {
                    out.push(13);
                    out.extend_from_slice(&src.0.to_le_bytes());
                    out.extend_from_slice(&mask.to_le_bytes());
                    out.extend_from_slice(&expected.to_le_bytes());
                }
                Inst::GuardEq { lhs, rhs } => {
                    out.push(14);
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                }
                Inst::GuardNotEq { lhs, rhs } => {
                    out.push(15);
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                }
                Inst::Label(l) => {
                    out.push(16);
                    out.extend_from_slice(&l.0.to_le_bytes());
                }
                Inst::Jump { target } => {
                    out.push(17);
                    out.extend_from_slice(&target.0.to_le_bytes());
                }
                Inst::BranchLt {
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    out.push(18);
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                    out.extend_from_slice(&if_true.0.to_le_bytes());
                    out.extend_from_slice(&if_false.0.to_le_bytes());
                }
                Inst::BranchEq {
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    out.push(19);
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                    out.extend_from_slice(&if_true.0.to_le_bytes());
                    out.extend_from_slice(&if_false.0.to_le_bytes());
                }
                Inst::Select {
                    dst,
                    cond,
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                } => {
                    out.push(20);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.push(cond as u8);
                    out.extend_from_slice(&lhs.0.to_le_bytes());
                    out.extend_from_slice(&rhs.0.to_le_bytes());
                    out.extend_from_slice(&if_true.0.to_le_bytes());
                    out.extend_from_slice(&if_false.0.to_le_bytes());
                }
                Inst::CallHelper {
                    dst,
                    helper_idx,
                    arg0,
                    arg1,
                } => {
                    out.push(21);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&helper_idx.to_le_bytes());
                    out.extend_from_slice(&arg0.0.to_le_bytes());
                    out.extend_from_slice(&arg1.0.to_le_bytes());
                }
                Inst::CallSlot {
                    dst,
                    slot_id,
                    arg0,
                    arg1,
                } => {
                    out.push(22);
                    out.extend_from_slice(&dst.0.to_le_bytes());
                    out.extend_from_slice(&slot_id.to_le_bytes());
                    out.extend_from_slice(&arg0.0.to_le_bytes());
                    out.extend_from_slice(&arg1.0.to_le_bytes());
                }
                Inst::Reduce { cost } => {
                    out.push(23);
                    out.extend_from_slice(&cost.to_le_bytes());
                }
                Inst::Ret { src } => {
                    out.push(24);
                    out.extend_from_slice(&src.0.to_le_bytes());
                }
            }
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        fn ru8(b: &[u8], p: &mut usize) -> Option<u8> {
            let v = *b.get(*p)?;
            *p += 1;
            Some(v)
        }
        fn ru16(b: &[u8], p: &mut usize) -> Option<u16> {
            let end = p.checked_add(2)?;
            let v = u16::from_le_bytes(b.get(*p..end)?.try_into().ok()?);
            *p = end;
            Some(v)
        }
        fn ru32(b: &[u8], p: &mut usize) -> Option<u32> {
            let end = p.checked_add(4)?;
            let v = u32::from_le_bytes(b.get(*p..end)?.try_into().ok()?);
            *p = end;
            Some(v)
        }
        fn ru64(b: &[u8], p: &mut usize) -> Option<u64> {
            let end = p.checked_add(8)?;
            let v = u64::from_le_bytes(b.get(*p..end)?.try_into().ok()?);
            *p = end;
            Some(v)
        }
        fn ri64(b: &[u8], p: &mut usize) -> Option<i64> {
            Some(ru64(b, p)? as i64)
        }
        fn rv(b: &[u8], p: &mut usize) -> Option<VReg> {
            Some(VReg(ru16(b, p)?))
        }
        fn rl(b: &[u8], p: &mut usize) -> Option<LabelId> {
            Some(LabelId(ru16(b, p)?))
        }

        let mut p = 0usize;
        let num_vregs = ru16(buf, &mut p)?;
        let num_labels = ru16(buf, &mut p)?;
        let count = ru32(buf, &mut p)? as usize;
        let mut insts = Vec::with_capacity(count);
        for _ in 0..count {
            let tag = ru8(buf, &mut p)?;
            let inst = match tag {
                1 => Inst::Param {
                    dst: rv(buf, &mut p)?,
                    index: ru8(buf, &mut p)?,
                },
                2 => Inst::ConstI64 {
                    dst: rv(buf, &mut p)?,
                    imm: ri64(buf, &mut p)?,
                },
                3 => Inst::Mov {
                    dst: rv(buf, &mut p)?,
                    src: rv(buf, &mut p)?,
                },
                4 => Inst::Add {
                    dst: rv(buf, &mut p)?,
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                },
                5 => Inst::Sub {
                    dst: rv(buf, &mut p)?,
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                },
                6 => Inst::Mul {
                    dst: rv(buf, &mut p)?,
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                },
                7 => Inst::Div {
                    dst: rv(buf, &mut p)?,
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                },
                8 => Inst::Mod {
                    dst: rv(buf, &mut p)?,
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                },
                9 => Inst::BitAnd {
                    dst: rv(buf, &mut p)?,
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                },
                10 => Inst::BitOr {
                    dst: rv(buf, &mut p)?,
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                },
                11 => Inst::ShlImm {
                    dst: rv(buf, &mut p)?,
                    src: rv(buf, &mut p)?,
                    shift: ru8(buf, &mut p)?,
                },
                12 => Inst::SarImm {
                    dst: rv(buf, &mut p)?,
                    src: rv(buf, &mut p)?,
                    shift: ru8(buf, &mut p)?,
                },
                13 => Inst::GuardTagEq {
                    src: rv(buf, &mut p)?,
                    mask: ru64(buf, &mut p)?,
                    expected: ru64(buf, &mut p)?,
                },
                14 => Inst::GuardEq {
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                },
                15 => Inst::GuardNotEq {
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                },
                16 => Inst::Label(rl(buf, &mut p)?),
                17 => Inst::Jump {
                    target: rl(buf, &mut p)?,
                },
                18 => Inst::BranchLt {
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                    if_true: rl(buf, &mut p)?,
                    if_false: rl(buf, &mut p)?,
                },
                19 => Inst::BranchEq {
                    lhs: rv(buf, &mut p)?,
                    rhs: rv(buf, &mut p)?,
                    if_true: rl(buf, &mut p)?,
                    if_false: rl(buf, &mut p)?,
                },
                20 => {
                    let dst = rv(buf, &mut p)?;
                    let cond = match ru8(buf, &mut p)? {
                        0 => SelectCond::Eq,
                        1 => SelectCond::Ne,
                        2 => SelectCond::Lt,
                        3 => SelectCond::Ult,
                        _ => return None,
                    };
                    Inst::Select {
                        dst,
                        cond,
                        lhs: rv(buf, &mut p)?,
                        rhs: rv(buf, &mut p)?,
                        if_true: rv(buf, &mut p)?,
                        if_false: rv(buf, &mut p)?,
                    }
                }
                21 => Inst::CallHelper {
                    dst: rv(buf, &mut p)?,
                    helper_idx: ru16(buf, &mut p)?,
                    arg0: rv(buf, &mut p)?,
                    arg1: rv(buf, &mut p)?,
                },
                22 => Inst::CallSlot {
                    dst: rv(buf, &mut p)?,
                    slot_id: ru32(buf, &mut p)?,
                    arg0: rv(buf, &mut p)?,
                    arg1: rv(buf, &mut p)?,
                },
                23 => Inst::Reduce {
                    cost: ru16(buf, &mut p)?,
                },
                24 => Inst::Ret {
                    src: rv(buf, &mut p)?,
                },
                _ => return None,
            };
            insts.push(inst);
        }
        if p != buf.len() {
            return None;
        }
        Some(Self {
            num_vregs,
            num_labels,
            insts,
        })
    }

    pub fn validate(&self) -> Result<(), IrError> {
        if self.insts.is_empty() {
            return Err(IrError::EmptyFunction);
        }
        if self.frame_bytes() > MAX_FRAME_BYTES {
            return Err(IrError::TooManyFrameSlots);
        }

        let check_vreg = |v: VReg| -> Result<(), IrError> {
            if v.0 >= self.num_vregs {
                Err(IrError::InvalidVReg(v))
            } else {
                Ok(())
            }
        };

        let mut bound_labels = vec![false; self.num_labels as usize];
        for inst in &self.insts {
            if let Inst::Label(l) = *inst {
                let idx = l.0 as usize;
                if idx >= bound_labels.len() {
                    return Err(IrError::UnboundLabel(l));
                }
                if bound_labels[idx] {
                    return Err(IrError::DuplicateLabel(l));
                }
                bound_labels[idx] = true;
            }
        }

        let check_label = |l: LabelId| -> Result<(), IrError> {
            let idx = l.0 as usize;
            if idx >= bound_labels.len() || !bound_labels[idx] {
                Err(IrError::UnboundLabel(l))
            } else {
                Ok(())
            }
        };

        for inst in &self.insts {
            match *inst {
                Inst::Param { dst, index } => {
                    check_vreg(dst)?;
                    if index > 2 {
                        return Err(IrError::InvalidParamIndex(index));
                    }
                }
                Inst::ConstI64 { dst, .. } => check_vreg(dst)?,
                Inst::Mov { dst, src } => {
                    check_vreg(dst)?;
                    check_vreg(src)?;
                }
                Inst::Add { dst, lhs, rhs }
                | Inst::Sub { dst, lhs, rhs }
                | Inst::Mul { dst, lhs, rhs }
                | Inst::Div { dst, lhs, rhs }
                | Inst::Mod { dst, lhs, rhs }
                | Inst::BitAnd { dst, lhs, rhs }
                | Inst::BitOr { dst, lhs, rhs } => {
                    check_vreg(dst)?;
                    check_vreg(lhs)?;
                    check_vreg(rhs)?;
                }
                Inst::ShlImm { dst, src, shift } | Inst::SarImm { dst, src, shift } => {
                    check_vreg(dst)?;
                    check_vreg(src)?;
                    if shift >= 64 {
                        return Err(IrError::InvalidShift(shift));
                    }
                }
                Inst::GuardTagEq { src, .. } => check_vreg(src)?,
                Inst::GuardEq { lhs, rhs } | Inst::GuardNotEq { lhs, rhs } => {
                    check_vreg(lhs)?;
                    check_vreg(rhs)?;
                }
                Inst::Label(_) => {}
                Inst::Jump { target } => check_label(target)?,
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
                    check_vreg(lhs)?;
                    check_vreg(rhs)?;
                    check_label(if_true)?;
                    check_label(if_false)?;
                }
                Inst::Select {
                    dst,
                    lhs,
                    rhs,
                    if_true,
                    if_false,
                    ..
                } => {
                    check_vreg(dst)?;
                    check_vreg(lhs)?;
                    check_vreg(rhs)?;
                    check_vreg(if_true)?;
                    check_vreg(if_false)?;
                }
                Inst::CallHelper {
                    dst, arg0, arg1, ..
                }
                | Inst::CallSlot {
                    dst, arg0, arg1, ..
                } => {
                    check_vreg(dst)?;
                    check_vreg(arg0)?;
                    check_vreg(arg1)?;
                }
                Inst::Reduce { cost } => {
                    if cost == 0 || cost > 4095 {
                        return Err(IrError::InvalidReduceCost(cost));
                    }
                }
                Inst::Ret { src } => check_vreg(src)?,
            }
        }

        Ok(())
    }
}

#[derive(Default)]
pub struct IrBuilder {
    num_vregs: u16,
    num_labels: u16,
    insts: Vec<Inst>,
}

impl IrBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn new_vreg(&mut self) -> VReg {
        let v = VReg(self.num_vregs);
        self.num_vregs = self.num_vregs.checked_add(1).expect("vreg overflow");
        v
    }

    pub fn new_label(&mut self) -> LabelId {
        let l = LabelId(self.num_labels);
        self.num_labels = self.num_labels.checked_add(1).expect("label overflow");
        l
    }

    pub fn next_inst_index(&self) -> u32 {
        self.insts.len() as u32
    }

    pub fn param(&mut self, index: u8) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::Param { dst, index });
        dst
    }

    pub fn const_i64(&mut self, imm: i64) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::ConstI64 { dst, imm });
        dst
    }

    pub fn mov(&mut self, dst: VReg, src: VReg) {
        self.insts.push(Inst::Mov { dst, src });
    }

    pub fn add(&mut self, lhs: VReg, rhs: VReg) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::Add { dst, lhs, rhs });
        dst
    }

    pub fn sub(&mut self, lhs: VReg, rhs: VReg) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::Sub { dst, lhs, rhs });
        dst
    }

    pub fn mul(&mut self, lhs: VReg, rhs: VReg) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::Mul { dst, lhs, rhs });
        dst
    }

    pub fn div(&mut self, lhs: VReg, rhs: VReg) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::Div { dst, lhs, rhs });
        dst
    }

    pub fn rem(&mut self, lhs: VReg, rhs: VReg) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::Mod { dst, lhs, rhs });
        dst
    }

    pub fn bit_and(&mut self, lhs: VReg, rhs: VReg) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::BitAnd { dst, lhs, rhs });
        dst
    }

    pub fn bit_or(&mut self, lhs: VReg, rhs: VReg) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::BitOr { dst, lhs, rhs });
        dst
    }

    pub fn shl_imm(&mut self, src: VReg, shift: u8) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::ShlImm { dst, src, shift });
        dst
    }

    pub fn sar_imm(&mut self, src: VReg, shift: u8) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::SarImm { dst, src, shift });
        dst
    }

    pub fn guard_tag_eq(&mut self, src: VReg, mask: u64, expected: u64) {
        self.insts.push(Inst::GuardTagEq {
            src,
            mask,
            expected,
        });
    }

    pub fn guard_eq(&mut self, lhs: VReg, rhs: VReg) {
        self.insts.push(Inst::GuardEq { lhs, rhs });
    }

    pub fn guard_ne(&mut self, lhs: VReg, rhs: VReg) {
        self.insts.push(Inst::GuardNotEq { lhs, rhs });
    }

    pub fn bind_label(&mut self, label: LabelId) {
        self.insts.push(Inst::Label(label));
    }

    pub fn jump(&mut self, target: LabelId) {
        self.insts.push(Inst::Jump { target });
    }

    pub fn branch_lt(&mut self, lhs: VReg, rhs: VReg, if_true: LabelId, if_false: LabelId) {
        self.insts.push(Inst::BranchLt {
            lhs,
            rhs,
            if_true,
            if_false,
        });
    }

    pub fn branch_eq(&mut self, lhs: VReg, rhs: VReg, if_true: LabelId, if_false: LabelId) {
        self.insts.push(Inst::BranchEq {
            lhs,
            rhs,
            if_true,
            if_false,
        });
    }

    pub fn select(
        &mut self,
        cond: SelectCond,
        lhs: VReg,
        rhs: VReg,
        if_true: VReg,
        if_false: VReg,
    ) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::Select {
            dst,
            cond,
            lhs,
            rhs,
            if_true,
            if_false,
        });
        dst
    }

    pub fn call_helper(&mut self, helper_idx: u16, arg0: VReg, arg1: VReg) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::CallHelper {
            dst,
            helper_idx,
            arg0,
            arg1,
        });
        dst
    }

    pub fn call_slot(&mut self, slot_id: u32, arg0: VReg, arg1: VReg) -> VReg {
        let dst = self.new_vreg();
        self.insts.push(Inst::CallSlot {
            dst,
            slot_id,
            arg0,
            arg1,
        });
        dst
    }

    pub fn ret(&mut self, src: VReg) {
        self.insts.push(Inst::Ret { src });
    }

    pub fn reduce(&mut self, cost: u16) {
        self.insts.push(Inst::Reduce { cost });
    }

    pub fn emit(&mut self, inst: Inst) {
        self.insts.push(inst);
    }

    pub fn build(self) -> Result<IrFunction, IrError> {
        let func = IrFunction {
            num_vregs: self.num_vregs,
            num_labels: self.num_labels,
            insts: self.insts,
        };
        func.validate()?;
        Ok(func)
    }
}
