use std::collections::BTreeMap;

use crate::ir::{IrBuilder, IrError, IrFunction, LabelId, VReg};
use crate::runtime_lifter::{LifterError, RuntimeCatalog};

pub const RUBY_QFALSE: i64 = 0x00;
pub const RUBY_QNIL: i64 = 0x04;
pub const RUBY_QTRUE: i64 = 0x14;
pub const RUBY_QUNDEF: i64 = 0x24;
pub const RUBY_FIXNUM_FLAG: i64 = 0x01;

pub const fn int2fix(n: i64) -> i64 {
    (n << 1) | 1
}

pub const fn fix2int(v: i64) -> i64 {
    v >> 1
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum YarvError {
    UnsupportedOpcode(String),
    MalformedProgram(String),
    StackUnderflow,
    StackOverflow,
    InvalidLocalIndex(u16),
    UnsupportedArity(u8),
    Lifter(LifterError),
    Ir(IrError),
}

impl From<LifterError> for YarvError {
    fn from(e: LifterError) -> Self {
        Self::Lifter(e)
    }
}

impl From<IrError> for YarvError {
    fn from(e: IrError) -> Self {
        Self::Ir(e)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum YarvOp {
    PutSelf,
    PutNil,
    PutBool(bool),
    PutFix(i64),
    Pop,
    Dup,
    GetLocal(u16),
    SetLocal(u16),
    OptPlus,
    OptMinus,
    OptMult,
    OptEq,
    OptNeq,
    OptLt,
    OptLe,
    OptGt,
    OptGe,
    Label(u16),
    Jump(u16),
    BranchIf(u16),
    BranchUnless(u16),
    SendSelfSlot { slot_id: u32, argc: u8 },
    Leave,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YarvIseq {
    pub local_size: u16,
    pub lead_num: u8,
    pub ops: Vec<YarvOp>,
}

pub fn parse_yarv_text(src: &str) -> Result<YarvIseq, YarvError> {
    let mut header: Option<(u16, u8)> = None;
    let mut ops = Vec::new();

    for (line_no, raw_line) in src.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let op = parts[0];
        let parse_u16 = |idx: usize| -> Result<u16, YarvError> {
            parts
                .get(idx)
                .ok_or_else(|| {
                    YarvError::MalformedProgram(format!("line {}: missing arg", line_no + 1))
                })?
                .parse::<u16>()
                .map_err(|_| YarvError::MalformedProgram(format!("line {}: bad u16", line_no + 1)))
        };
        let parse_u32 = |idx: usize| -> Result<u32, YarvError> {
            parts
                .get(idx)
                .ok_or_else(|| {
                    YarvError::MalformedProgram(format!("line {}: missing arg", line_no + 1))
                })?
                .parse::<u32>()
                .map_err(|_| YarvError::MalformedProgram(format!("line {}: bad u32", line_no + 1)))
        };
        let parse_i64 = |idx: usize| -> Result<i64, YarvError> {
            parts
                .get(idx)
                .ok_or_else(|| {
                    YarvError::MalformedProgram(format!("line {}: missing arg", line_no + 1))
                })?
                .parse::<i64>()
                .map_err(|_| YarvError::MalformedProgram(format!("line {}: bad i64", line_no + 1)))
        };
        let parse_u8 = |idx: usize| -> Result<u8, YarvError> {
            parts
                .get(idx)
                .ok_or_else(|| {
                    YarvError::MalformedProgram(format!("line {}: missing arg", line_no + 1))
                })?
                .parse::<u8>()
                .map_err(|_| YarvError::MalformedProgram(format!("line {}: bad u8", line_no + 1)))
        };

        match op {
            "HEADER" => {
                let local_size = parse_u16(1)?;
                let lead_num = parse_u8(2)?;
                header = Some((local_size, lead_num));
            }
            "PUTSELF" => ops.push(YarvOp::PutSelf),
            "PUTNIL" => ops.push(YarvOp::PutNil),
            "PUTBOOL" => {
                let v = parse_u8(1)?;
                ops.push(YarvOp::PutBool(v != 0));
            }
            "PUTFIX" => ops.push(YarvOp::PutFix(parse_i64(1)?)),
            "POP" => ops.push(YarvOp::Pop),
            "DUP" => ops.push(YarvOp::Dup),
            "GETLOCAL" => ops.push(YarvOp::GetLocal(parse_u16(1)?)),
            "SETLOCAL" => ops.push(YarvOp::SetLocal(parse_u16(1)?)),
            "OPT_PLUS" => ops.push(YarvOp::OptPlus),
            "OPT_MINUS" => ops.push(YarvOp::OptMinus),
            "OPT_MULT" => ops.push(YarvOp::OptMult),
            "OPT_EQ" => ops.push(YarvOp::OptEq),
            "OPT_NEQ" => ops.push(YarvOp::OptNeq),
            "OPT_LT" => ops.push(YarvOp::OptLt),
            "OPT_LE" => ops.push(YarvOp::OptLe),
            "OPT_GT" => ops.push(YarvOp::OptGt),
            "OPT_GE" => ops.push(YarvOp::OptGe),
            "LABEL" => ops.push(YarvOp::Label(parse_u16(1)?)),
            "JUMP" => ops.push(YarvOp::Jump(parse_u16(1)?)),
            "BRANCHIF" => ops.push(YarvOp::BranchIf(parse_u16(1)?)),
            "BRANCHUNLESS" => ops.push(YarvOp::BranchUnless(parse_u16(1)?)),
            "SEND_SELF_SLOT" => ops.push(YarvOp::SendSelfSlot {
                slot_id: parse_u32(1)?,
                argc: parse_u8(2)?,
            }),
            "LEAVE" => ops.push(YarvOp::Leave),
            other => return Err(YarvError::UnsupportedOpcode(other.to_string())),
        }
    }

    let (local_size, lead_num) = header.ok_or_else(|| {
        YarvError::MalformedProgram("missing HEADER <local_size> <lead_num>".to_string())
    })?;
    Ok(YarvIseq {
        local_size,
        lead_num,
        ops,
    })
}

#[derive(Clone, Copy)]
enum CmpKind {
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
}

fn cmp_kind(op: &YarvOp) -> Option<CmpKind> {
    match op {
        YarvOp::OptEq => Some(CmpKind::Eq),
        YarvOp::OptNeq => Some(CmpKind::Neq),
        YarvOp::OptLt => Some(CmpKind::Lt),
        YarvOp::OptLe => Some(CmpKind::Le),
        YarvOp::OptGt => Some(CmpKind::Gt),
        YarvOp::OptGe => Some(CmpKind::Ge),
        _ => None,
    }
}

fn emit_cmp_branch(
    b: &mut IrBuilder,
    kind: CmpKind,
    lhs: VReg,
    rhs: VReg,
    true_lbl: LabelId,
    false_lbl: LabelId,
) {
    match kind {
        CmpKind::Eq => b.branch_eq(lhs, rhs, true_lbl, false_lbl),
        CmpKind::Neq => b.branch_eq(lhs, rhs, false_lbl, true_lbl),
        CmpKind::Lt => b.branch_lt(lhs, rhs, true_lbl, false_lbl),
        CmpKind::Gt => b.branch_lt(rhs, lhs, true_lbl, false_lbl),
        CmpKind::Le => b.branch_lt(rhs, lhs, false_lbl, true_lbl),
        CmpKind::Ge => b.branch_lt(lhs, rhs, false_lbl, true_lbl),
    }
}

pub fn compile_yarv_to_ir(iseq: &YarvIseq) -> Result<IrFunction, YarvError> {
    compile_yarv_core(iseq, None)
}

pub fn compile_yarv_with_runtime(
    iseq: &YarvIseq,
    catalog: &RuntimeCatalog,
) -> Result<IrFunction, YarvError> {
    compile_yarv_core(iseq, Some(catalog))
}

fn compile_yarv_core(
    iseq: &YarvIseq,
    catalog: Option<&RuntimeCatalog>,
) -> Result<IrFunction, YarvError> {
    if iseq.lead_num > 2 {
        return Err(YarvError::UnsupportedArity(iseq.lead_num));
    }
    if (iseq.local_size as usize) < (iseq.lead_num as usize) || iseq.local_size > 64 {
        return Err(YarvError::MalformedProgram(
            "invalid local_size relative to lead_num".to_string(),
        ));
    }

    let mut b = IrBuilder::new();
    let mut locals = Vec::with_capacity(iseq.local_size as usize);
    for i in 0..iseq.local_size {
        if i < iseq.lead_num as u16 {
            locals.push(b.param(i as u8));
        } else if let Some(cat) = catalog {
            locals.push(cat.splice_handler(&mut b, "const_null", &[])?);
        } else {
            locals.push(b.const_i64(RUBY_QNIL));
        }
    }

    let ep_max = iseq.local_size + 2;
    let resolve_local = |ep_idx: u16| -> Result<usize, YarvError> {
        if ep_idx < 3 || ep_idx > ep_max {
            return Err(YarvError::InvalidLocalIndex(ep_idx));
        }
        Ok((ep_max - ep_idx) as usize)
    };

    let mut label_map: BTreeMap<u16, LabelId> = BTreeMap::new();
    let mut referenced_labels = std::collections::BTreeSet::new();
    for op in &iseq.ops {
        match *op {
            YarvOp::Label(id) => {
                label_map.entry(id).or_insert_with(|| b.new_label());
            }
            YarvOp::Jump(t) | YarvOp::BranchIf(t) | YarvOp::BranchUnless(t) => {
                referenced_labels.insert(t);
            }
            _ => {}
        }
    }

    let mut label_stacks: BTreeMap<u16, Vec<VReg>> = BTreeMap::new();
    let mut stack: Vec<VReg> = Vec::new();
    let mut reachable = true;

    let prepare_jump_stack = |b: &mut IrBuilder,
                              label_stacks: &mut BTreeMap<u16, Vec<VReg>>,
                              target: u16,
                              cur_stack: &[VReg]|
     -> Result<(), YarvError> {
        if cur_stack.len() > 32 {
            return Err(YarvError::StackOverflow);
        }
        if let Some(target_slots) = label_stacks.get(&target) {
            if target_slots.len() != cur_stack.len() {
                return Err(YarvError::MalformedProgram(format!(
                    "stack depth mismatch jumping to label {target}"
                )));
            }
            for (&dst, &src) in target_slots.iter().zip(cur_stack.iter()) {
                if dst != src {
                    b.mov(dst, src);
                }
            }
        } else {
            let mut slots = Vec::with_capacity(cur_stack.len());
            for &src in cur_stack {
                let slot = b.new_vreg();
                b.mov(slot, src);
                slots.push(slot);
            }
            label_stacks.insert(target, slots);
        }
        Ok(())
    };

    let mut idx = 0usize;
    while idx < iseq.ops.len() {
        let op = iseq.ops[idx].clone();
        if let YarvOp::Label(id) = op {
            if reachable {
                if let Some(existing) = label_stacks.get(&id) {
                    if existing.len() != stack.len() {
                        return Err(YarvError::MalformedProgram(format!(
                            "stack depth mismatch falling into label {id}"
                        )));
                    }
                    for (&dst, &src) in existing.iter().zip(stack.iter()) {
                        if dst != src {
                            b.mov(dst, src);
                        }
                    }
                    stack = existing.clone();
                } else {
                    label_stacks.insert(id, stack.clone());
                }
                b.bind_label(label_map[&id]);
            } else if let Some(entry_stack) = label_stacks.get(&id) {
                reachable = true;
                stack = entry_stack.clone();
                b.bind_label(label_map[&id]);
            } else if referenced_labels.contains(&id) {
                // Backward-targeted loop header (e.g. CRuby bottom-tested `while` body).
                label_stacks.insert(id, Vec::new());
                reachable = true;
                stack = Vec::new();
                b.bind_label(label_map[&id]);
            }
            idx += 1;
            continue;
        }

        if !reachable {
            idx += 1;
            continue;
        }

        if catalog.is_none() {
            if let Some(kind) = cmp_kind(&op) {
                let rhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let lhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                b.guard_tag_eq(lhs, 1, 1);
                b.guard_tag_eq(rhs, 1, 1);

                match iseq.ops.get(idx + 1) {
                    Some(YarvOp::BranchIf(target)) | Some(YarvOp::BranchUnless(target)) => {
                        let is_unless = matches!(iseq.ops[idx + 1], YarvOp::BranchUnless(_));
                        let target_id = *target;
                        let target_lbl = *label_map.get(&target_id).ok_or_else(|| {
                            YarvError::MalformedProgram(format!("unknown label {target_id}"))
                        })?;
                        prepare_jump_stack(&mut b, &mut label_stacks, target_id, &stack)?;
                        let fallthrough = b.new_label();
                        let (t_lbl, f_lbl) = if is_unless {
                            (fallthrough, target_lbl)
                        } else {
                            (target_lbl, fallthrough)
                        };
                        emit_cmp_branch(&mut b, kind, lhs, rhs, t_lbl, f_lbl);
                        b.bind_label(fallthrough);
                        idx += 2;
                        continue;
                    }
                    _ => {
                        let res = b.new_vreg();
                        let l_true = b.new_label();
                        let l_false = b.new_label();
                        let l_done = b.new_label();
                        emit_cmp_branch(&mut b, kind, lhs, rhs, l_true, l_false);
                        b.bind_label(l_true);
                        let qtrue = b.const_i64(RUBY_QTRUE);
                        b.mov(res, qtrue);
                        b.jump(l_done);
                        b.bind_label(l_false);
                        let qfalse = b.const_i64(RUBY_QFALSE);
                        b.mov(res, qfalse);
                        b.jump(l_done);
                        b.bind_label(l_done);
                        stack.push(res);
                        idx += 1;
                        continue;
                    }
                }
            }
        }

        match op {
            YarvOp::PutSelf | YarvOp::PutNil => {
                if let Some(cat) = catalog {
                    stack.push(cat.splice_handler(&mut b, "const_null", &[])?);
                } else {
                    stack.push(b.const_i64(RUBY_QNIL));
                }
            }
            YarvOp::PutBool(v) => {
                if let Some(cat) = catalog {
                    let raw = b.const_i64(if v { 1 } else { 0 });
                    stack.push(cat.splice_handler(&mut b, "const_bool", &[raw])?);
                } else {
                    stack.push(b.const_i64(if v { RUBY_QTRUE } else { RUBY_QFALSE }));
                }
            }
            YarvOp::PutFix(n) => {
                if let Some(cat) = catalog {
                    let raw = b.const_i64(n);
                    stack.push(cat.splice_handler(&mut b, "const_int", &[raw])?);
                } else {
                    stack.push(b.const_i64(int2fix(n)));
                }
            }
            YarvOp::Pop => {
                stack.pop().ok_or(YarvError::StackUnderflow)?;
            }
            YarvOp::Dup => {
                let top = *stack.last().ok_or(YarvError::StackUnderflow)?;
                stack.push(top);
            }
            YarvOp::GetLocal(ep_idx) => {
                let li = resolve_local(ep_idx)?;
                stack.push(locals[li]);
            }
            YarvOp::SetLocal(ep_idx) => {
                let li = resolve_local(ep_idx)?;
                let val = stack.pop().ok_or(YarvError::StackUnderflow)?;
                b.mov(locals[li], val);
            }
            YarvOp::OptPlus | YarvOp::OptMinus => {
                let rhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let lhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                if let Some(cat) = catalog {
                    let op_name = if matches!(op, YarvOp::OptPlus) {
                        "add"
                    } else {
                        "sub"
                    };
                    stack.push(cat.splice_handler(&mut b, op_name, &[lhs, rhs])?);
                } else {
                    b.guard_tag_eq(lhs, 1, 1);
                    b.guard_tag_eq(rhs, 1, 1);
                    let ua = b.sar_imm(lhs, 1);
                    let ub = b.sar_imm(rhs, 1);
                    let u = if matches!(op, YarvOp::OptPlus) {
                        b.add(ua, ub)
                    } else {
                        b.sub(ua, ub)
                    };
                    let shl = b.shl_imm(u, 1);
                    let rt = b.sar_imm(shl, 1);
                    b.guard_eq(rt, u);
                    let one = b.const_i64(1);
                    stack.push(b.bit_or(shl, one));
                }
            }
            YarvOp::OptMult => {
                let rhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let lhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                if let Some(cat) = catalog {
                    stack.push(cat.splice_handler(&mut b, "mul", &[lhs, rhs])?);
                } else {
                    b.guard_tag_eq(lhs, 1, 1);
                    b.guard_tag_eq(rhs, 1, 1);
                    let ua = b.sar_imm(lhs, 1);
                    let ub = b.sar_imm(rhs, 1);
                    // Guard 31-bit signed operand range so product fits 63-bit Fixnum without overflow.
                    let a_shl = b.shl_imm(ua, 33);
                    let a_chk = b.sar_imm(a_shl, 33);
                    b.guard_eq(a_chk, ua);
                    let b_shl = b.shl_imm(ub, 33);
                    let b_chk = b.sar_imm(b_shl, 33);
                    b.guard_eq(b_chk, ub);
                    let u = b.mul(ua, ub);
                    let shl = b.shl_imm(u, 1);
                    let one = b.const_i64(1);
                    stack.push(b.bit_or(shl, one));
                }
            }
            YarvOp::OptEq
            | YarvOp::OptNeq
            | YarvOp::OptLt
            | YarvOp::OptLe
            | YarvOp::OptGt
            | YarvOp::OptGe => {
                let cat = catalog.expect("legacy path handles comparisons above");
                let rhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let lhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let name = match op {
                    YarvOp::OptEq => "eq",
                    YarvOp::OptNeq => "neq",
                    YarvOp::OptLt => "lt",
                    YarvOp::OptLe => "le",
                    YarvOp::OptGt => "gt",
                    YarvOp::OptGe => "ge",
                    _ => unreachable!(),
                };
                stack.push(cat.splice_handler(&mut b, name, &[lhs, rhs])?);
            }
            YarvOp::Jump(target) => {
                let target_lbl = *label_map.get(&target).ok_or_else(|| {
                    YarvError::MalformedProgram(format!("unknown label {target}"))
                })?;
                prepare_jump_stack(&mut b, &mut label_stacks, target, &stack)?;
                b.jump(target_lbl);
                reachable = false;
            }
            YarvOp::BranchIf(target) | YarvOp::BranchUnless(target) => {
                let is_unless = matches!(op, YarvOp::BranchUnless(_));
                let cond = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let target_lbl = *label_map.get(&target).ok_or_else(|| {
                    YarvError::MalformedProgram(format!("unknown label {target}"))
                })?;
                prepare_jump_stack(&mut b, &mut label_stacks, target, &stack)?;
                let fallthrough = b.new_label();
                let zero = b.const_i64(0);
                let truthy = if let Some(cat) = catalog {
                    cat.splice_handler(&mut b, "is_truthy", &[cond])?
                } else {
                    let mask = b.const_i64(!RUBY_QNIL);
                    b.bit_and(cond, mask)
                };
                if is_unless {
                    b.branch_eq(truthy, zero, target_lbl, fallthrough);
                } else {
                    b.branch_eq(truthy, zero, fallthrough, target_lbl);
                }
                b.bind_label(fallthrough);
            }
            YarvOp::SendSelfSlot { slot_id, argc } => {
                if argc > 2 {
                    return Err(YarvError::UnsupportedArity(argc));
                }
                let mut null_sentinel = || -> Result<VReg, YarvError> {
                    if let Some(cat) = catalog {
                        Ok(cat.splice_handler(&mut b, "const_null", &[])?)
                    } else {
                        Ok(b.const_i64(RUBY_QNIL))
                    }
                };
                let arg1 = if argc == 2 {
                    stack.pop().ok_or(YarvError::StackUnderflow)?
                } else {
                    null_sentinel()?
                };
                let arg0 = if argc >= 1 {
                    stack.pop().ok_or(YarvError::StackUnderflow)?
                } else {
                    null_sentinel()?
                };
                let _recv = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let res = b.call_slot(slot_id, arg0, arg1);
                let qundef = if let Some(cat) = catalog {
                    cat.splice_handler(&mut b, "const_undef", &[])?
                } else {
                    b.const_i64(RUBY_QUNDEF)
                };
                b.guard_ne(res, qundef);
                stack.push(res);
            }
            YarvOp::Leave => {
                let ret = stack.pop().ok_or(YarvError::StackUnderflow)?;
                b.ret(ret);
                reachable = false;
            }
            YarvOp::Label(_) => unreachable!(),
        }

        if stack.len() > 32 {
            return Err(YarvError::StackOverflow);
        }
        idx += 1;
    }

    Ok(b.build()?)
}
