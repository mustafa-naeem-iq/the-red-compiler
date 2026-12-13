use std::collections::BTreeMap;

use crate::ir::{IrBuilder, IrError, IrFunction, LabelId, VReg};
use crate::runtime_lifter::{LifterError, RuntimeCatalog};

pub const RUBY_QFALSE: i64 = 0x00;
pub const RUBY_QNIL: i64 = 0x04;
pub const RUBY_QTRUE: i64 = 0x14;
pub const RUBY_QUNDEF: i64 = 0x24;
pub const RUBY_FIXNUM_FLAG: i64 = 0x01;

pub const RT_HELPER_IVAR_GET: u16 = 0;
pub const RT_HELPER_IVAR_SET: u16 = 1;
pub const RT_HELPER_CONST_GET: u16 = 2;
pub const RT_HELPER_LITERAL: u16 = 3;
pub const RT_HELPER_PUTSTRING: u16 = 4;
pub const RT_HELPER_SEND0: u16 = 5;
pub const RT_HELPER_PUSH_ARG: u16 = 6;
pub const RT_HELPER_SEND_N: u16 = 7;
pub const RT_HELPER_NEWARRAY: u16 = 8;
pub const RT_HELPER_NEWHASH: u16 = 9;
pub const RT_HELPER_OPT_PLUS: u16 = 10;
pub const RT_HELPER_OPT_MINUS: u16 = 11;
pub const RT_HELPER_OPT_MULT: u16 = 12;
pub const RT_HELPER_OPT_EQ: u16 = 13;
pub const RT_HELPER_OPT_NEQ: u16 = 14;
pub const RT_HELPER_OPT_LT: u16 = 15;
pub const RT_HELPER_OPT_LE: u16 = 16;
pub const RT_HELPER_OPT_GT: u16 = 17;
pub const RT_HELPER_OPT_GE: u16 = 18;
pub const RT_HELPER_OPT_AREF: u16 = 19;
pub const RT_HELPER_OPT_ASET: u16 = 20;
pub const RT_HELPER_OPT_NOT: u16 = 21;
pub const RT_HELPER_OPT_NIL_P: u16 = 22;
pub const RT_HELPER_OPT_EMPTY_P: u16 = 23;
pub const RT_HELPER_OPT_LENGTH: u16 = 24;
pub const RT_HELPER_OPT_SIZE: u16 = 25;
pub const RT_HELPER_OPT_SUCC: u16 = 26;
pub const RT_HELPER_OPT_LTLT: u16 = 27;
pub const RT_HELPER_DEFINED_IVAR: u16 = 28;
pub const RT_HELPER_OBJTOSTRING: u16 = 29;
pub const RT_HELPER_ANYTOSTRING: u16 = 30;
pub const RT_HELPER_CONCATSTRINGS: u16 = 31;
pub const RT_HELPER_DUPARRAY: u16 = 32;
pub const RT_HELPER_EXTRA_ARG: u16 = 33;
pub const RT_HELPER_ARGC: u16 = 34;
pub const RT_HELPER_COUNT: usize = 35;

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
pub enum ArrayLitItem {
    Fix(i64),
    Bool(bool),
    Nil,
    Sym(Vec<u8>),
    StrFrozen(Vec<u8>),
    StrMut(Vec<u8>),
    FloatBits(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum YarvOp {
    PutSelf,
    PutNil,
    PutBool(bool),
    PutFix(i64),
    PutFloat(u64),
    PutSym(Vec<u8>),
    PutStrFrozen(Vec<u8>),
    PutStrMut(Vec<u8>),
    DupArray(Vec<ArrayLitItem>),
    Pop,
    Dup,
    DupN(usize),
    Nop,
    Swap,
    TopN(usize),
    SetN(usize),
    AdjustStack(usize),
    GetLocal(u16),
    SetLocal(u16),
    GetIvar(Vec<u8>),
    SetIvar(Vec<u8>),
    DefinedIvar {
        name: Vec<u8>,
        push_true: bool,
    },
    GetConstPath {
        is_absolute: bool,
        segments: Vec<Vec<u8>>,
    },
    NewArray(u16),
    NewHash(u16),
    ObjToString,
    AnyToString,
    ConcatStrings(u16),
    OptPlus,
    OptMinus,
    OptMult,
    OptEq,
    OptNeq,
    OptLt,
    OptLe,
    OptGt,
    OptGe,
    OptAref,
    OptAset,
    OptNot,
    OptNilP,
    OptEmptyP,
    OptLength,
    OptSize,
    OptSucc,
    OptLtLt,
    Label(u16),
    Jump(u16),
    BranchIf(u16),
    BranchUnless(u16),
    BranchNil(u16),
    SendSelfSlot {
        slot_id: u32,
        argc: u8,
    },
    SendRt {
        argc: u8,
        is_fcall: bool,
        mid: Vec<u8>,
    },
    Leave,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YarvIseq {
    pub local_size: u16,
    pub lead_num: u8,
    pub opt_labels: Vec<u16>,
    pub ops: Vec<YarvOp>,
}

fn decode_hex_payload(s: &str) -> Result<Vec<u8>, YarvError> {
    if s == "-" {
        return Ok(Vec::new());
    }
    let bytes = s.as_bytes();
    if bytes.len() % 2 != 0 {
        return Err(YarvError::MalformedProgram(
            "odd hex payload length".to_string(),
        ));
    }
    let hex_nibble = |b: u8| -> Result<u8, YarvError> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(YarvError::MalformedProgram("invalid hex char".to_string())),
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

pub fn parse_yarv_text(src: &str) -> Result<YarvIseq, YarvError> {
    let mut header: Option<(u16, u8, Vec<u16>)> = None;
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
        let parse_usize = |idx: usize| -> Result<usize, YarvError> {
            parts
                .get(idx)
                .ok_or_else(|| {
                    YarvError::MalformedProgram(format!("line {}: missing arg", line_no + 1))
                })?
                .parse::<usize>()
                .map_err(|_| {
                    YarvError::MalformedProgram(format!("line {}: bad usize", line_no + 1))
                })
        };
        let get_str = |idx: usize| -> Result<&str, YarvError> {
            parts.get(idx).copied().ok_or_else(|| {
                YarvError::MalformedProgram(format!("line {}: missing arg", line_no + 1))
            })
        };

        match op {
            "HEADER" => {
                let local_size = parse_u16(1)?;
                let lead_num = parse_u8(2)?;
                let mut opt_labels = Vec::new();
                for i in 3..parts.len() {
                    opt_labels.push(parse_u16(i)?);
                }
                header = Some((local_size, lead_num, opt_labels));
            }
            "PUTSELF" => ops.push(YarvOp::PutSelf),
            "PUTNIL" => ops.push(YarvOp::PutNil),
            "PUTBOOL" => {
                let v = parse_u8(1)?;
                ops.push(YarvOp::PutBool(v != 0));
            }
            "PUTFIX" => ops.push(YarvOp::PutFix(parse_i64(1)?)),
            "PUTFLOAT_HEX" => {
                let bits = u64::from_str_radix(get_str(1)?, 16)
                    .map_err(|_| YarvError::MalformedProgram("bad float hex".to_string()))?;
                ops.push(YarvOp::PutFloat(bits));
            }
            "PUTSYM_HEX" => ops.push(YarvOp::PutSym(decode_hex_payload(get_str(1)?)?)),
            "PUTSTR_FROZEN_HEX" => ops.push(YarvOp::PutStrFrozen(decode_hex_payload(get_str(1)?)?)),
            "PUTSTR_MUT_HEX" => ops.push(YarvOp::PutStrMut(decode_hex_payload(get_str(1)?)?)),
            "DUPARRAY" => {
                let cnt = parse_usize(1)?;
                if parts.len() != cnt + 2 {
                    return Err(YarvError::MalformedProgram(
                        "DUPARRAY count mismatch".to_string(),
                    ));
                }
                let mut elems = Vec::with_capacity(cnt);
                for &tok in &parts[2..] {
                    if tok == "N" {
                        elems.push(ArrayLitItem::Nil);
                    } else if let Some(rest) = tok.strip_prefix("I:") {
                        let v = rest.parse::<i64>().map_err(|_| {
                            YarvError::MalformedProgram("DUPARRAY bad int".to_string())
                        })?;
                        elems.push(ArrayLitItem::Fix(v));
                    } else if let Some(rest) = tok.strip_prefix("B:") {
                        elems.push(ArrayLitItem::Bool(rest != "0"));
                    } else if let Some(rest) = tok.strip_prefix("Y:") {
                        elems.push(ArrayLitItem::Sym(decode_hex_payload(rest)?));
                    } else if let Some(rest) = tok.strip_prefix("S:") {
                        elems.push(ArrayLitItem::StrFrozen(decode_hex_payload(rest)?));
                    } else if let Some(rest) = tok.strip_prefix("M:") {
                        elems.push(ArrayLitItem::StrMut(decode_hex_payload(rest)?));
                    } else if let Some(rest) = tok.strip_prefix("F:") {
                        let bits = u64::from_str_radix(rest, 16).map_err(|_| {
                            YarvError::MalformedProgram("DUPARRAY bad float".to_string())
                        })?;
                        elems.push(ArrayLitItem::FloatBits(bits));
                    } else {
                        return Err(YarvError::MalformedProgram(
                            "DUPARRAY unknown tag".to_string(),
                        ));
                    }
                }
                ops.push(YarvOp::DupArray(elems));
            }
            "POP" => ops.push(YarvOp::Pop),
            "DUP" => ops.push(YarvOp::Dup),
            "DUPN" => ops.push(YarvOp::DupN(parse_usize(1)?)),
            "NOP" => ops.push(YarvOp::Nop),
            "SWAP" => ops.push(YarvOp::Swap),
            "TOPN" => ops.push(YarvOp::TopN(parse_usize(1)?)),
            "SETN" => ops.push(YarvOp::SetN(parse_usize(1)?)),
            "ADJUSTSTACK" => ops.push(YarvOp::AdjustStack(parse_usize(1)?)),
            "GETLOCAL" => ops.push(YarvOp::GetLocal(parse_u16(1)?)),
            "SETLOCAL" => ops.push(YarvOp::SetLocal(parse_u16(1)?)),
            "GETIVAR_HEX" => ops.push(YarvOp::GetIvar(decode_hex_payload(get_str(1)?)?)),
            "SETIVAR_HEX" => ops.push(YarvOp::SetIvar(decode_hex_payload(get_str(1)?)?)),
            "DEFINED_IVAR" => ops.push(YarvOp::DefinedIvar {
                name: decode_hex_payload(get_str(1)?)?,
                push_true: parse_u8(2)? != 0,
            }),
            "GETCONST" => {
                let is_absolute = parse_u8(1)? != 0;
                if parts.len() < 3 {
                    return Err(YarvError::MalformedProgram(format!(
                        "line {}: GETCONST requires >= 1 segment",
                        line_no + 1
                    )));
                }
                let mut segments = Vec::with_capacity(parts.len() - 2);
                for &seg in &parts[2..] {
                    segments.push(decode_hex_payload(seg)?);
                }
                ops.push(YarvOp::GetConstPath {
                    is_absolute,
                    segments,
                });
            }
            "NEWARRAY" => ops.push(YarvOp::NewArray(parse_u16(1)?)),
            "NEWHASH" => ops.push(YarvOp::NewHash(parse_u16(1)?)),
            "OBJTOSTRING" => ops.push(YarvOp::ObjToString),
            "ANYTOSTRING" => ops.push(YarvOp::AnyToString),
            "CONCATSTRINGS" => ops.push(YarvOp::ConcatStrings(parse_u16(1)?)),
            "OPT_PLUS" => ops.push(YarvOp::OptPlus),
            "OPT_MINUS" => ops.push(YarvOp::OptMinus),
            "OPT_MULT" => ops.push(YarvOp::OptMult),
            "OPT_EQ" => ops.push(YarvOp::OptEq),
            "OPT_NEQ" => ops.push(YarvOp::OptNeq),
            "OPT_LT" => ops.push(YarvOp::OptLt),
            "OPT_LE" => ops.push(YarvOp::OptLe),
            "OPT_GT" => ops.push(YarvOp::OptGt),
            "OPT_GE" => ops.push(YarvOp::OptGe),
            "OPT_AREF" => ops.push(YarvOp::OptAref),
            "OPT_ASET" => ops.push(YarvOp::OptAset),
            "OPT_NOT" => ops.push(YarvOp::OptNot),
            "OPT_NIL_P" => ops.push(YarvOp::OptNilP),
            "OPT_EMPTY_P" => ops.push(YarvOp::OptEmptyP),
            "OPT_LENGTH" => ops.push(YarvOp::OptLength),
            "OPT_SIZE" => ops.push(YarvOp::OptSize),
            "OPT_SUCC" => ops.push(YarvOp::OptSucc),
            "OPT_LTLT" => ops.push(YarvOp::OptLtLt),
            "LABEL" => ops.push(YarvOp::Label(parse_u16(1)?)),
            "JUMP" => ops.push(YarvOp::Jump(parse_u16(1)?)),
            "BRANCHIF" => ops.push(YarvOp::BranchIf(parse_u16(1)?)),
            "BRANCHUNLESS" => ops.push(YarvOp::BranchUnless(parse_u16(1)?)),
            "BRANCHNIL" => ops.push(YarvOp::BranchNil(parse_u16(1)?)),
            "SEND_SELF_SLOT" => ops.push(YarvOp::SendSelfSlot {
                slot_id: parse_u32(1)?,
                argc: parse_u8(2)?,
            }),
            "SEND_RT" => ops.push(YarvOp::SendRt {
                argc: parse_u8(1)?,
                is_fcall: parse_u8(2)? != 0,
                mid: decode_hex_payload(get_str(3)?)?,
            }),
            "LEAVE" => ops.push(YarvOp::Leave),
            other => return Err(YarvError::UnsupportedOpcode(other.to_string())),
        }
    }

    let (local_size, lead_num, opt_labels) = header.ok_or_else(|| {
        YarvError::MalformedProgram("missing HEADER <local_size> <lead_num>".to_string())
    })?;
    Ok(YarvIseq {
        local_size,
        lead_num,
        opt_labels,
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
    compile_yarv_core(iseq, None, 0)
}

pub fn compile_yarv_with_runtime(
    iseq: &YarvIseq,
    catalog: &RuntimeCatalog,
) -> Result<IrFunction, YarvError> {
    compile_yarv_core(iseq, Some(catalog), 0)
}

pub fn compile_yarv_for_slot(
    iseq: &YarvIseq,
    catalog: Option<&RuntimeCatalog>,
    slot_id: u32,
) -> Result<IrFunction, YarvError> {
    compile_yarv_core(iseq, catalog, slot_id)
}

fn pack_slot_key(slot_id: u32, local_idx: u16) -> i64 {
    (((slot_id as u64) << 16) | (local_idx as u64)) as i64
}

fn compile_yarv_core(
    iseq: &YarvIseq,
    catalog: Option<&RuntimeCatalog>,
    slot_id: u32,
) -> Result<IrFunction, YarvError> {
    let opt_count = iseq.opt_labels.len().saturating_sub(1);
    let total_params = (iseq.lead_num as usize) + opt_count;
    if total_params > 6 {
        return Err(YarvError::UnsupportedArity(total_params as u8));
    }
    if (!iseq.opt_labels.is_empty() && iseq.opt_labels.len() < 2)
        || (iseq.local_size as usize) < total_params
        || iseq.local_size > 64
    {
        return Err(YarvError::MalformedProgram(
            "invalid local_size relative to lead_num".to_string(),
        ));
    }

    let has_side_effects = iseq.ops.iter().any(|op| {
        matches!(
            op,
            YarvOp::SetIvar(_)
                | YarvOp::DefinedIvar { .. }
                | YarvOp::GetConstPath { .. }
                | YarvOp::SendRt { .. }
                | YarvOp::OptAref
                | YarvOp::OptAset
                | YarvOp::OptNot
                | YarvOp::OptNilP
                | YarvOp::OptEmptyP
                | YarvOp::OptLength
                | YarvOp::OptSize
                | YarvOp::OptSucc
                | YarvOp::OptLtLt
                | YarvOp::NewArray(_)
                | YarvOp::NewHash(_)
                | YarvOp::ObjToString
                | YarvOp::AnyToString
                | YarvOp::ConcatStrings(_)
                | YarvOp::DupArray(_)
                | YarvOp::PutStrMut(_)
                | YarvOp::PutFloat(_)
        )
    });

    // Assign per-slot table indices in exact `iseq.ops` order before CFG skipping
    // so runtime table population (`cruby.rs`) always matches 1-to-1.
    let mut op_table_idx = vec![0u16; iseq.ops.len()];
    let mut ivar_cnt = 0u16;
    let mut lit_cnt = 0u16;
    let mut const_cnt = 0u16;
    let mut send_cnt = 0u16;
    for (i, op) in iseq.ops.iter().enumerate() {
        let slot = &mut op_table_idx[i];
        match op {
            YarvOp::GetIvar(_) | YarvOp::SetIvar(_) | YarvOp::DefinedIvar { .. } => {
                *slot = ivar_cnt;
                ivar_cnt = ivar_cnt
                    .checked_add(1)
                    .ok_or_else(|| YarvError::MalformedProgram("too many ivars".to_string()))?;
            }
            YarvOp::PutSym(_)
            | YarvOp::PutStrFrozen(_)
            | YarvOp::PutStrMut(_)
            | YarvOp::PutFloat(_)
            | YarvOp::DupArray(_) => {
                *slot = lit_cnt;
                lit_cnt = lit_cnt
                    .checked_add(1)
                    .ok_or_else(|| YarvError::MalformedProgram("too many literals".to_string()))?;
            }
            YarvOp::GetConstPath { .. } => {
                *slot = const_cnt;
                const_cnt = const_cnt
                    .checked_add(1)
                    .ok_or_else(|| YarvError::MalformedProgram("too many consts".to_string()))?;
            }
            YarvOp::SendRt { .. } => {
                *slot = send_cnt;
                send_cnt = send_cnt
                    .checked_add(1)
                    .ok_or_else(|| YarvError::MalformedProgram("too many sends".to_string()))?;
            }
            _ => {}
        }
    }

    let mut b = IrBuilder::new();
    let mut locals = Vec::with_capacity(iseq.local_size as usize);
    let zero_reg = if total_params > 2 || !iseq.opt_labels.is_empty() {
        Some(b.const_i64(0))
    } else {
        None
    };
    for i in 0..iseq.local_size {
        let idx_us = i as usize;
        if idx_us < total_params {
            if idx_us < 2 {
                locals.push(b.param(i as u8));
            } else {
                let eidx = b.const_i64((idx_us - 2) as i64);
                let z = zero_reg.unwrap();
                locals.push(b.call_helper(RT_HELPER_EXTRA_ARG, eidx, z));
            }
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
            YarvOp::Jump(t)
            | YarvOp::BranchIf(t)
            | YarvOp::BranchUnless(t)
            | YarvOp::BranchNil(t) => {
                referenced_labels.insert(t);
            }
            _ => {}
        }
    }
    for &lbl in &iseq.opt_labels {
        referenced_labels.insert(lbl);
    }

    let mut label_stacks: BTreeMap<u16, Vec<VReg>> = BTreeMap::new();
    let mut stack: Vec<VReg> = Vec::new();
    let mut reachable = true;

    if !iseq.opt_labels.is_empty() {
        let z = zero_reg.unwrap();
        let argc_v = b.call_helper(RT_HELPER_ARGC, z, z);
        let num_cases = iseq.opt_labels.len();
        for (i, &opt_id) in iseq.opt_labels[..num_cases - 1].iter().enumerate() {
            let target_lbl = *label_map.get(&opt_id).ok_or_else(|| {
                YarvError::MalformedProgram(format!("unknown opt label {opt_id}"))
            })?;
            label_stacks.insert(opt_id, Vec::new());
            let expected = b.const_i64((iseq.lead_num as usize + i) as i64);
            let next_chk = b.new_label();
            b.branch_eq(argc_v, expected, target_lbl, next_chk);
            b.bind_label(next_chk);
        }
        let max_opt_id = iseq.opt_labels[num_cases - 1];
        let max_lbl = *label_map.get(&max_opt_id).ok_or_else(|| {
            YarvError::MalformedProgram(format!("unknown opt label {max_opt_id}"))
        })?;
        label_stacks.insert(max_opt_id, Vec::new());
        b.jump(max_lbl);
        reachable = false;
    }

    let prepare_jump_stack = |b: &mut IrBuilder,
                              label_stacks: &mut BTreeMap<u16, Vec<VReg>>,
                              target: u16,
                              cur_stack: &[VReg]|
     -> Result<(), YarvError> {
        if cur_stack.len() > 64 {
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

        if catalog.is_none() && !has_side_effects {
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

        let local_tbl_idx = op_table_idx[idx];
        match op {
            YarvOp::PutSelf => {
                stack.push(b.param(2));
            }
            YarvOp::PutNil => {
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
            YarvOp::PutSym(_) | YarvOp::PutStrFrozen(_) | YarvOp::PutFloat(_) => {
                let key = b.const_i64(pack_slot_key(slot_id, local_tbl_idx));
                let zero = b.const_i64(0);
                stack.push(b.call_helper(RT_HELPER_LITERAL, key, zero));
            }
            YarvOp::PutStrMut(_) => {
                let key = b.const_i64(pack_slot_key(slot_id, local_tbl_idx));
                let zero = b.const_i64(0);
                stack.push(b.call_helper(RT_HELPER_PUTSTRING, key, zero));
            }
            YarvOp::DupArray(_) => {
                let key = b.const_i64(pack_slot_key(slot_id, local_tbl_idx));
                let zero = b.const_i64(0);
                stack.push(b.call_helper(RT_HELPER_DUPARRAY, key, zero));
            }
            YarvOp::Pop => {
                stack.pop().ok_or(YarvError::StackUnderflow)?;
            }
            YarvOp::Dup => {
                let top = *stack.last().ok_or(YarvError::StackUnderflow)?;
                stack.push(top);
            }
            YarvOp::DupN(n) => {
                if stack.len() < n {
                    return Err(YarvError::StackUnderflow);
                }
                let start = stack.len() - n;
                let extra: Vec<VReg> = stack[start..].to_vec();
                stack.extend(extra);
            }
            YarvOp::Nop => {}
            YarvOp::Swap => {
                let len = stack.len();
                if len < 2 {
                    return Err(YarvError::StackUnderflow);
                }
                stack.swap(len - 1, len - 2);
            }
            YarvOp::TopN(n) => {
                if stack.len() <= n {
                    return Err(YarvError::StackUnderflow);
                }
                let val = stack[stack.len() - 1 - n];
                stack.push(val);
            }
            YarvOp::SetN(n) => {
                let len = stack.len();
                if len <= n {
                    return Err(YarvError::StackUnderflow);
                }
                let top = stack[len - 1];
                stack[len - 1 - n] = top;
            }
            YarvOp::AdjustStack(n) => {
                if stack.len() < n {
                    return Err(YarvError::StackUnderflow);
                }
                stack.truncate(stack.len() - n);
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
            YarvOp::GetIvar(_) => {
                let recv = b.param(2);
                let key = b.const_i64(pack_slot_key(slot_id, local_tbl_idx));
                stack.push(b.call_helper(RT_HELPER_IVAR_GET, recv, key));
            }
            YarvOp::SetIvar(_) => {
                let val = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let key = b.const_i64(pack_slot_key(slot_id, local_tbl_idx));
                let _ = b.call_helper(RT_HELPER_IVAR_SET, val, key);
            }
            YarvOp::DefinedIvar { push_true, .. } => {
                let pt = b.const_i64(if push_true { 1 } else { 0 });
                let key = b.const_i64(pack_slot_key(slot_id, local_tbl_idx));
                stack.push(b.call_helper(RT_HELPER_DEFINED_IVAR, pt, key));
            }
            YarvOp::GetConstPath { .. } => {
                let key = b.const_i64(pack_slot_key(slot_id, local_tbl_idx));
                let zero = b.const_i64(0);
                stack.push(b.call_helper(RT_HELPER_CONST_GET, key, zero));
            }
            YarvOp::NewArray(n) => {
                let count = n as usize;
                if count > 16 {
                    return Err(YarvError::UnsupportedOpcode("NEWARRAY_LARGE".to_string()));
                }
                if stack.len() < count {
                    return Err(YarvError::StackUnderflow);
                }
                let start = stack.len() - count;
                let items: Vec<VReg> = stack.drain(start..).collect();
                let zero = b.const_i64(0);
                for item in items {
                    let _ = b.call_helper(RT_HELPER_PUSH_ARG, item, zero);
                }
                let cnt_v = b.const_i64(count as i64);
                stack.push(b.call_helper(RT_HELPER_NEWARRAY, cnt_v, zero));
            }
            YarvOp::NewHash(n) => {
                let count = n as usize;
                if count > 16 || count % 2 != 0 {
                    return Err(YarvError::UnsupportedOpcode("NEWHASH_LARGE".to_string()));
                }
                if stack.len() < count {
                    return Err(YarvError::StackUnderflow);
                }
                let start = stack.len() - count;
                let items: Vec<VReg> = stack.drain(start..).collect();
                let zero = b.const_i64(0);
                for item in items {
                    let _ = b.call_helper(RT_HELPER_PUSH_ARG, item, zero);
                }
                let cnt_v = b.const_i64(count as i64);
                stack.push(b.call_helper(RT_HELPER_NEWHASH, cnt_v, zero));
            }
            YarvOp::ObjToString => {
                let val = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let zero = b.const_i64(0);
                stack.push(b.call_helper(RT_HELPER_OBJTOSTRING, val, zero));
            }
            YarvOp::AnyToString => {
                let coerced = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let orig = stack.pop().ok_or(YarvError::StackUnderflow)?;
                stack.push(b.call_helper(RT_HELPER_ANYTOSTRING, orig, coerced));
            }
            YarvOp::ConcatStrings(n) => {
                let count = n as usize;
                if count > 16 {
                    return Err(YarvError::UnsupportedOpcode(
                        "CONCATSTRINGS_LARGE".to_string(),
                    ));
                }
                if stack.len() < count {
                    return Err(YarvError::StackUnderflow);
                }
                let start = stack.len() - count;
                let items: Vec<VReg> = stack.drain(start..).collect();
                let zero = b.const_i64(0);
                for item in items {
                    let _ = b.call_helper(RT_HELPER_PUSH_ARG, item, zero);
                }
                let cnt_v = b.const_i64(count as i64);
                stack.push(b.call_helper(RT_HELPER_CONCATSTRINGS, cnt_v, zero));
            }
            YarvOp::OptPlus | YarvOp::OptMinus => {
                let rhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let lhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                if has_side_effects {
                    let helper_idx = if matches!(op, YarvOp::OptPlus) {
                        RT_HELPER_OPT_PLUS
                    } else {
                        RT_HELPER_OPT_MINUS
                    };
                    stack.push(b.call_helper(helper_idx, lhs, rhs));
                } else if let Some(cat) = catalog {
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
                if has_side_effects {
                    stack.push(b.call_helper(RT_HELPER_OPT_MULT, lhs, rhs));
                } else if let Some(cat) = catalog {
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
                let rhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let lhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                if has_side_effects {
                    let helper_idx = match op {
                        YarvOp::OptEq => RT_HELPER_OPT_EQ,
                        YarvOp::OptNeq => RT_HELPER_OPT_NEQ,
                        YarvOp::OptLt => RT_HELPER_OPT_LT,
                        YarvOp::OptLe => RT_HELPER_OPT_LE,
                        YarvOp::OptGt => RT_HELPER_OPT_GT,
                        YarvOp::OptGe => RT_HELPER_OPT_GE,
                        _ => unreachable!(),
                    };
                    stack.push(b.call_helper(helper_idx, lhs, rhs));
                } else {
                    let cat = catalog.expect("legacy path handles comparisons above");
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
            }
            YarvOp::OptAref => {
                let key = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let recv = stack.pop().ok_or(YarvError::StackUnderflow)?;
                stack.push(b.call_helper(RT_HELPER_OPT_AREF, recv, key));
            }
            YarvOp::OptAset => {
                let val = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let key = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let recv = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let zero = b.const_i64(0);
                let _ = b.call_helper(RT_HELPER_PUSH_ARG, val, zero);
                stack.push(b.call_helper(RT_HELPER_OPT_ASET, recv, key));
            }
            YarvOp::OptNot
            | YarvOp::OptNilP
            | YarvOp::OptEmptyP
            | YarvOp::OptLength
            | YarvOp::OptSize
            | YarvOp::OptSucc => {
                let recv = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let zero = b.const_i64(0);
                let helper_idx = match op {
                    YarvOp::OptNot => RT_HELPER_OPT_NOT,
                    YarvOp::OptNilP => RT_HELPER_OPT_NIL_P,
                    YarvOp::OptEmptyP => RT_HELPER_OPT_EMPTY_P,
                    YarvOp::OptLength => RT_HELPER_OPT_LENGTH,
                    YarvOp::OptSize => RT_HELPER_OPT_SIZE,
                    YarvOp::OptSucc => RT_HELPER_OPT_SUCC,
                    _ => unreachable!(),
                };
                stack.push(b.call_helper(helper_idx, recv, zero));
            }
            YarvOp::OptLtLt => {
                let rhs = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let recv = stack.pop().ok_or(YarvError::StackUnderflow)?;
                stack.push(b.call_helper(RT_HELPER_OPT_LTLT, recv, rhs));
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
            YarvOp::BranchNil(target) => {
                let cond = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let target_lbl = *label_map.get(&target).ok_or_else(|| {
                    YarvError::MalformedProgram(format!("unknown label {target}"))
                })?;
                prepare_jump_stack(&mut b, &mut label_stacks, target, &stack)?;
                let fallthrough = b.new_label();
                let qnil = b.const_i64(RUBY_QNIL);
                b.branch_eq(cond, qnil, target_lbl, fallthrough);
                b.bind_label(fallthrough);
            }
            YarvOp::SendSelfSlot {
                slot_id: callee_slot,
                argc,
            } => {
                if has_side_effects {
                    return Err(YarvError::UnsupportedOpcode(
                        "SEND_SELF_SLOT_IN_SIDE_EFFECT_FN".to_string(),
                    ));
                }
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
                let res = b.call_slot(callee_slot, arg0, arg1);
                let qundef = if let Some(cat) = catalog {
                    cat.splice_handler(&mut b, "const_undef", &[])?
                } else {
                    b.const_i64(RUBY_QUNDEF)
                };
                b.guard_ne(res, qundef);
                stack.push(res);
            }
            YarvOp::SendRt { argc, .. } => {
                let count = argc as usize;
                if count > 16 {
                    return Err(YarvError::UnsupportedArity(argc));
                }
                if stack.len() < count + 1 {
                    return Err(YarvError::StackUnderflow);
                }
                let args_start = stack.len() - count;
                let args: Vec<VReg> = stack.drain(args_start..).collect();
                let recv = stack.pop().ok_or(YarvError::StackUnderflow)?;
                let key = b.const_i64(pack_slot_key(slot_id, local_tbl_idx));
                if count == 0 {
                    stack.push(b.call_helper(RT_HELPER_SEND0, recv, key));
                } else {
                    let zero = b.const_i64(0);
                    for arg in args {
                        let _ = b.call_helper(RT_HELPER_PUSH_ARG, arg, zero);
                    }
                    stack.push(b.call_helper(RT_HELPER_SEND_N, recv, key));
                }
            }
            YarvOp::Leave => {
                let ret = stack.pop().ok_or(YarvError::StackUnderflow)?;
                b.ret(ret);
                reachable = false;
            }
            YarvOp::Label(_) => unreachable!(),
        }

        if stack.len() > 64 {
            return Err(YarvError::StackOverflow);
        }
        idx += 1;
    }

    Ok(b.build()?)
}
