use std::collections::BTreeMap;

use crate::ir::{IrBuilder, IrError, IrFunction, LabelId, VReg};
use crate::runtime_lifter::{LifterError, RuntimeCatalog};

pub const ZEND_IS_UNDEF: i64 = 0x0;
pub const ZEND_IS_NULL: i64 = 0x1;
pub const ZEND_IS_FALSE: i64 = 0x2;
pub const ZEND_IS_TRUE: i64 = 0x3;
pub const ZEND_IS_LONG: i64 = 0x4;
pub const ZEND_IS_STR_NUMERIC: i64 = 0x6;
pub const ZEND_IS_STRING: i64 = 0x8;

pub const fn zend_null() -> i64 {
    ZEND_IS_NULL
}

pub const fn zend_bool(b: bool) -> i64 {
    if b {
        ZEND_IS_TRUE
    } else {
        ZEND_IS_FALSE
    }
}

pub const fn zend_long(n: i64) -> i64 {
    ((n as u64) << 4) as i64 | ZEND_IS_LONG
}

pub const fn zend_numeric_str(n: i64) -> i64 {
    ((n as u64) << 4) as i64 | ZEND_IS_STR_NUMERIC
}

pub const fn zend_non_numeric_str(non_empty: bool) -> i64 {
    let payload = if non_empty { 1i64 << 4 } else { 0 };
    payload | ZEND_IS_STRING
}

pub const fn zend_as_long(v: i64) -> i64 {
    v >> 4
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZendError {
    MalformedProgram(String),
    UnsupportedOpcode(String),
    InvalidRegister(u16),
    UnsupportedArity(u8),
    Lifter(LifterError),
    Ir(IrError),
}

impl From<LifterError> for ZendError {
    fn from(e: LifterError) -> Self {
        Self::Lifter(e)
    }
}

impl From<IrError> for ZendError {
    fn from(e: IrError) -> Self {
        Self::Ir(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZendOperand {
    Reg(u16),
    Int(i64),
    Bool(bool),
    Null,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZendOp {
    Recv {
        dst: u16,
        index: u8,
    },
    Assign {
        dst: u16,
        src: ZendOperand,
    },
    Add {
        dst: u16,
        op1: ZendOperand,
        op2: ZendOperand,
    },
    Sub {
        dst: u16,
        op1: ZendOperand,
        op2: ZendOperand,
    },
    Mul {
        dst: u16,
        op1: ZendOperand,
        op2: ZendOperand,
    },
    IsEqual {
        dst: u16,
        op1: ZendOperand,
        op2: ZendOperand,
    },
    IsNotEqual {
        dst: u16,
        op1: ZendOperand,
        op2: ZendOperand,
    },
    IsSmaller {
        dst: u16,
        op1: ZendOperand,
        op2: ZendOperand,
    },
    IsSmallerOrEqual {
        dst: u16,
        op1: ZendOperand,
        op2: ZendOperand,
    },
    Label(u16),
    Jmp(u16),
    JmpZ {
        cond: ZendOperand,
        target: u16,
    },
    JmpNz {
        cond: ZendOperand,
        target: u16,
    },
    CallSlot {
        dst: u16,
        slot_id: u32,
        op1: ZendOperand,
        op2: ZendOperand,
    },
    Return(ZendOperand),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZendOpArray {
    pub num_regs: u16,
    pub num_params: u8,
    pub ops: Vec<ZendOp>,
}

fn parse_zend_operand(tok: &str, line_no: usize) -> Result<ZendOperand, ZendError> {
    if let Some(reg_s) = tok.strip_prefix('$') {
        let reg = reg_s
            .parse::<u16>()
            .map_err(|_| ZendError::MalformedProgram(format!("line {}: bad reg", line_no + 1)))?;
        Ok(ZendOperand::Reg(reg))
    } else if tok == "true" {
        Ok(ZendOperand::Bool(true))
    } else if tok == "false" {
        Ok(ZendOperand::Bool(false))
    } else if tok == "null" {
        Ok(ZendOperand::Null)
    } else if let Ok(n) = tok.parse::<i64>() {
        Ok(ZendOperand::Int(n))
    } else {
        Err(ZendError::MalformedProgram(format!(
            "line {}: bad operand {tok}",
            line_no + 1
        )))
    }
}

pub fn parse_zend_text(src: &str) -> Result<ZendOpArray, ZendError> {
    let mut header: Option<(u16, u8)> = None;
    let mut ops = Vec::new();

    for (line_no, raw_line) in src.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let op = parts[0];
        let parse_u16 = |idx: usize| -> Result<u16, ZendError> {
            parts
                .get(idx)
                .ok_or_else(|| {
                    ZendError::MalformedProgram(format!("line {}: missing arg", line_no + 1))
                })?
                .parse::<u16>()
                .map_err(|_| ZendError::MalformedProgram(format!("line {}: bad u16", line_no + 1)))
        };
        let parse_u32 = |idx: usize| -> Result<u32, ZendError> {
            parts
                .get(idx)
                .ok_or_else(|| {
                    ZendError::MalformedProgram(format!("line {}: missing arg", line_no + 1))
                })?
                .parse::<u32>()
                .map_err(|_| ZendError::MalformedProgram(format!("line {}: bad u32", line_no + 1)))
        };
        let parse_u8 = |idx: usize| -> Result<u8, ZendError> {
            parts
                .get(idx)
                .ok_or_else(|| {
                    ZendError::MalformedProgram(format!("line {}: missing arg", line_no + 1))
                })?
                .parse::<u8>()
                .map_err(|_| ZendError::MalformedProgram(format!("line {}: bad u8", line_no + 1)))
        };
        let parse_op = |idx: usize| -> Result<ZendOperand, ZendError> {
            let tok = parts.get(idx).ok_or_else(|| {
                ZendError::MalformedProgram(format!("line {}: missing operand", line_no + 1))
            })?;
            parse_zend_operand(tok, line_no)
        };

        match op {
            "HEADER" => header = Some((parse_u16(1)?, parse_u8(2)?)),
            "RECV" => ops.push(ZendOp::Recv {
                dst: parse_u16(1)?,
                index: parse_u8(2)?,
            }),
            "ASSIGN" => ops.push(ZendOp::Assign {
                dst: parse_u16(1)?,
                src: parse_op(2)?,
            }),
            "ADD" => ops.push(ZendOp::Add {
                dst: parse_u16(1)?,
                op1: parse_op(2)?,
                op2: parse_op(3)?,
            }),
            "SUB" => ops.push(ZendOp::Sub {
                dst: parse_u16(1)?,
                op1: parse_op(2)?,
                op2: parse_op(3)?,
            }),
            "MUL" => ops.push(ZendOp::Mul {
                dst: parse_u16(1)?,
                op1: parse_op(2)?,
                op2: parse_op(3)?,
            }),
            "IS_EQUAL" => ops.push(ZendOp::IsEqual {
                dst: parse_u16(1)?,
                op1: parse_op(2)?,
                op2: parse_op(3)?,
            }),
            "IS_NOT_EQUAL" => ops.push(ZendOp::IsNotEqual {
                dst: parse_u16(1)?,
                op1: parse_op(2)?,
                op2: parse_op(3)?,
            }),
            "IS_SMALLER" => ops.push(ZendOp::IsSmaller {
                dst: parse_u16(1)?,
                op1: parse_op(2)?,
                op2: parse_op(3)?,
            }),
            "IS_SMALLER_OR_EQUAL" => ops.push(ZendOp::IsSmallerOrEqual {
                dst: parse_u16(1)?,
                op1: parse_op(2)?,
                op2: parse_op(3)?,
            }),
            "LABEL" => ops.push(ZendOp::Label(parse_u16(1)?)),
            "JMP" => ops.push(ZendOp::Jmp(parse_u16(1)?)),
            "JMPZ" => ops.push(ZendOp::JmpZ {
                cond: parse_op(1)?,
                target: parse_u16(2)?,
            }),
            "JMPNZ" => ops.push(ZendOp::JmpNz {
                cond: parse_op(1)?,
                target: parse_u16(2)?,
            }),
            "CALL_SLOT" => ops.push(ZendOp::CallSlot {
                dst: parse_u16(1)?,
                slot_id: parse_u32(2)?,
                op1: parse_op(3)?,
                op2: parse_op(4)?,
            }),
            "RETURN" => ops.push(ZendOp::Return(parse_op(1)?)),
            other => return Err(ZendError::UnsupportedOpcode(other.to_string())),
        }
    }

    let (num_regs, num_params) = header.ok_or_else(|| {
        ZendError::MalformedProgram("missing HEADER <num_regs> <num_params>".to_string())
    })?;
    Ok(ZendOpArray {
        num_regs,
        num_params,
        ops,
    })
}

pub fn compile_zend_with_runtime(
    program: &ZendOpArray,
    catalog: &RuntimeCatalog,
) -> Result<IrFunction, ZendError> {
    if program.num_params > 2 {
        return Err(ZendError::UnsupportedArity(program.num_params));
    }
    if program.num_regs == 0 || program.num_regs > 64 {
        return Err(ZendError::MalformedProgram(
            "invalid Zend num_regs".to_string(),
        ));
    }

    let mut b = IrBuilder::new();
    let mut regs = Vec::with_capacity(program.num_regs as usize);
    let init_null = catalog.splice_handler(&mut b, "const_null", &[])?;
    for _ in 0..program.num_regs {
        let r = b.new_vreg();
        b.mov(r, init_null);
        regs.push(r);
    }

    let mut label_map: BTreeMap<u16, LabelId> = BTreeMap::new();
    for op in &program.ops {
        if let ZendOp::Label(id) = *op {
            label_map.entry(id).or_insert_with(|| b.new_label());
        }
    }

    let check_reg = |r: u16| -> Result<usize, ZendError> {
        if r >= program.num_regs {
            Err(ZendError::InvalidRegister(r))
        } else {
            Ok(r as usize)
        }
    };

    let resolve_op =
        |b: &mut IrBuilder, regs: &[VReg], op: ZendOperand| -> Result<VReg, ZendError> {
            match op {
                ZendOperand::Reg(r) => {
                    let idx = check_reg(r)?;
                    Ok(regs[idx])
                }
                ZendOperand::Int(n) => {
                    let raw = b.const_i64(n);
                    Ok(catalog.splice_handler(b, "const_int", &[raw])?)
                }
                ZendOperand::Bool(v) => {
                    let raw = b.const_i64(if v { 1 } else { 0 });
                    Ok(catalog.splice_handler(b, "const_bool", &[raw])?)
                }
                ZendOperand::Null => Ok(catalog.splice_handler(b, "const_null", &[])?),
            }
        };

    for op in &program.ops {
        match *op {
            ZendOp::Recv { dst, index } => {
                if index >= program.num_params {
                    return Err(ZendError::UnsupportedArity(index + 1));
                }
                let idx = check_reg(dst)?;
                let p = b.param(index);
                b.mov(regs[idx], p);
            }
            ZendOp::Assign { dst, src } => {
                let idx = check_reg(dst)?;
                let val = resolve_op(&mut b, &regs, src)?;
                b.mov(regs[idx], val);
            }
            ZendOp::Add { dst, op1, op2 }
            | ZendOp::Sub { dst, op1, op2 }
            | ZendOp::Mul { dst, op1, op2 }
            | ZendOp::IsEqual { dst, op1, op2 }
            | ZendOp::IsNotEqual { dst, op1, op2 }
            | ZendOp::IsSmaller { dst, op1, op2 }
            | ZendOp::IsSmallerOrEqual { dst, op1, op2 } => {
                let d_idx = check_reg(dst)?;
                let v1 = resolve_op(&mut b, &regs, op1)?;
                let v2 = resolve_op(&mut b, &regs, op2)?;
                let name = match op {
                    ZendOp::Add { .. } => "add",
                    ZendOp::Sub { .. } => "sub",
                    ZendOp::Mul { .. } => "mul",
                    ZendOp::IsEqual { .. } => "eq",
                    ZendOp::IsNotEqual { .. } => "neq",
                    ZendOp::IsSmaller { .. } => "lt",
                    ZendOp::IsSmallerOrEqual { .. } => "le",
                    _ => unreachable!(),
                };
                let res = catalog.splice_handler(&mut b, name, &[v1, v2])?;
                b.mov(regs[d_idx], res);
            }
            ZendOp::Label(id) => b.bind_label(label_map[&id]),
            ZendOp::Jmp(target) => {
                let lbl = *label_map.get(&target).ok_or_else(|| {
                    ZendError::MalformedProgram(format!("unknown label {target}"))
                })?;
                b.jump(lbl);
            }
            ZendOp::JmpZ { cond, target } | ZendOp::JmpNz { cond, target } => {
                let is_jmpz = matches!(op, ZendOp::JmpZ { .. });
                let lbl = *label_map.get(&target).ok_or_else(|| {
                    ZendError::MalformedProgram(format!("unknown label {target}"))
                })?;
                let c_v = resolve_op(&mut b, &regs, cond)?;
                let truthy = catalog.splice_handler(&mut b, "is_truthy", &[c_v])?;
                let zero = b.const_i64(0);
                let fallthrough = b.new_label();
                if is_jmpz {
                    b.branch_eq(truthy, zero, lbl, fallthrough);
                } else {
                    b.branch_eq(truthy, zero, fallthrough, lbl);
                }
                b.bind_label(fallthrough);
            }
            ZendOp::CallSlot {
                dst,
                slot_id,
                op1,
                op2,
            } => {
                let d_idx = check_reg(dst)?;
                let a0 = resolve_op(&mut b, &regs, op1)?;
                let a1 = resolve_op(&mut b, &regs, op2)?;
                let res = b.call_slot(slot_id, a0, a1);
                let undef = catalog.splice_handler(&mut b, "const_undef", &[])?;
                b.guard_ne(res, undef);
                b.mov(regs[d_idx], res);
            }
            ZendOp::Return(op) => {
                let v = resolve_op(&mut b, &regs, op)?;
                b.ret(v);
            }
        }
    }

    Ok(b.build()?)
}
