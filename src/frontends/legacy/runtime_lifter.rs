use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::ir::{Inst, IrBuilder, IrError, IrFunction, LabelId, SelectCond, VReg};
use crate::opt;

const BUILTIN_MRI_C: &str = include_str!("../../../runtimes/mri_runtime.c");
const BUILTIN_ZEND_C: &str = include_str!("../../../runtimes/zend_runtime.c");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LifterError {
    ClangFailed(String),
    Io(String),
    ParseError(String),
    MissingHandler(String),
    ArityMismatch {
        op: String,
        expected: usize,
        got: usize,
    },
    UnsupportedInstruction(String),
    Ir(IrError),
}

impl From<IrError> for LifterError {
    fn from(e: IrError) -> Self {
        Self::Ir(e)
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeCatalog {
    pub prefix: String,
    pub handlers: BTreeMap<String, IrFunction>,
    pub arities: BTreeMap<String, usize>,
}

pub fn compile_c_to_llvm_ir(c_source: &str) -> Result<String, LifterError> {
    let mut child = Command::new("clang")
        .args([
            "-x",
            "c",
            "-",
            "-S",
            "-emit-llvm",
            "-O1",
            "-fno-vectorize",
            "-fno-slp-vectorize",
            "-fno-asynchronous-unwind-tables",
            "-fno-stack-protector",
            "-o",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| LifterError::ClangFailed(format!("failed to launch clang: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(c_source.as_bytes())
            .map_err(|e| LifterError::Io(e.to_string()))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| LifterError::Io(e.to_string()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(LifterError::ClangFailed(stderr.into_owned()));
    }

    String::from_utf8(output.stdout).map_err(|e| LifterError::ParseError(e.to_string()))
}

impl RuntimeCatalog {
    pub fn from_c_source(prefix: &str, c_source: &str) -> Result<Self, LifterError> {
        let llvm_ir = compile_c_to_llvm_ir(c_source)?;
        lift_llvm_ir_module(prefix, &llvm_ir)
    }

    pub fn from_c_file(prefix: &str, path: impl AsRef<Path>) -> Result<Self, LifterError> {
        let src = fs::read_to_string(path).map_err(|e| LifterError::Io(e.to_string()))?;
        Self::from_c_source(prefix, &src)
    }

    pub fn mri_builtin() -> Result<Self, LifterError> {
        Self::from_c_source("mri", BUILTIN_MRI_C)
    }

    pub fn zend_builtin() -> Result<Self, LifterError> {
        Self::from_c_source("zend", BUILTIN_ZEND_C)
    }

    pub fn handler(&self, op: &str) -> Result<&IrFunction, LifterError> {
        self.handlers
            .get(op)
            .ok_or_else(|| LifterError::MissingHandler(format!("{}_{op}", self.prefix)))
    }

    pub fn splice_handler(
        &self,
        b: &mut IrBuilder,
        op: &str,
        args: &[VReg],
    ) -> Result<VReg, LifterError> {
        let expected = *self
            .arities
            .get(op)
            .ok_or_else(|| LifterError::MissingHandler(format!("{}_{op}", self.prefix)))?;
        if args.len() != expected {
            return Err(LifterError::ArityMismatch {
                op: op.to_string(),
                expected,
                got: args.len(),
            });
        }
        let func = self.handler(op)?;

        let mut vmap = Vec::with_capacity(func.num_vregs as usize);
        let mut param_bound = vec![false; func.num_vregs as usize];
        for _ in 0..func.num_vregs {
            vmap.push(VReg(0));
        }
        for inst in &func.insts {
            if let Inst::Param { dst, index } = *inst {
                vmap[dst.0 as usize] = args[index as usize];
                param_bound[dst.0 as usize] = true;
            }
        }
        for i in 0..func.num_vregs as usize {
            if !param_bound[i] {
                vmap[i] = b.new_vreg();
            }
        }
        let mut lmap = Vec::with_capacity(func.num_labels as usize);
        for _ in 0..func.num_labels {
            lmap.push(b.new_label());
        }

        let map_v = |v: VReg| vmap[v.0 as usize];
        let map_l = |l: LabelId| lmap[l.0 as usize];

        let ret_count = func
            .insts
            .iter()
            .filter(|i| matches!(i, Inst::Ret { .. }))
            .count();
        let straight_line_ret = func.num_labels == 0
            && ret_count == 1
            && matches!(func.insts.last(), Some(Inst::Ret { .. }));

        if straight_line_ret {
            for inst in &func.insts[..func.insts.len() - 1] {
                emit_spliced_inst(b, inst, &map_v, &map_l);
            }
            if let Some(Inst::Ret { src }) = func.insts.last() {
                return Ok(map_v(*src));
            }
            unreachable!();
        }

        let ret_vreg = b.new_vreg();
        let done_lbl = b.new_label();
        for inst in &func.insts {
            if let Inst::Ret { src } = *inst {
                b.mov(ret_vreg, map_v(src));
                b.jump(done_lbl);
            } else {
                emit_spliced_inst(b, inst, &map_v, &map_l);
            }
        }
        b.bind_label(done_lbl);
        Ok(ret_vreg)
    }
}

fn emit_spliced_inst(
    b: &mut IrBuilder,
    inst: &Inst,
    map_v: &dyn Fn(VReg) -> VReg,
    map_l: &dyn Fn(LabelId) -> LabelId,
) {
    match *inst {
        Inst::Param { .. } => {}
        Inst::ConstI64 { dst, imm } => b.emit(Inst::ConstI64 {
            dst: map_v(dst),
            imm,
        }),
        Inst::Mov { dst, src } => b.mov(map_v(dst), map_v(src)),
        Inst::Add { dst, lhs, rhs } => b.emit(Inst::Add {
            dst: map_v(dst),
            lhs: map_v(lhs),
            rhs: map_v(rhs),
        }),
        Inst::Sub { dst, lhs, rhs } => b.emit(Inst::Sub {
            dst: map_v(dst),
            lhs: map_v(lhs),
            rhs: map_v(rhs),
        }),
        Inst::Mul { dst, lhs, rhs } => b.emit(Inst::Mul {
            dst: map_v(dst),
            lhs: map_v(lhs),
            rhs: map_v(rhs),
        }),
        Inst::Div { dst, lhs, rhs } => b.emit(Inst::Div {
            dst: map_v(dst),
            lhs: map_v(lhs),
            rhs: map_v(rhs),
        }),
        Inst::Mod { dst, lhs, rhs } => b.emit(Inst::Mod {
            dst: map_v(dst),
            lhs: map_v(lhs),
            rhs: map_v(rhs),
        }),
        Inst::BitAnd { dst, lhs, rhs } => b.emit(Inst::BitAnd {
            dst: map_v(dst),
            lhs: map_v(lhs),
            rhs: map_v(rhs),
        }),
        Inst::BitOr { dst, lhs, rhs } => b.emit(Inst::BitOr {
            dst: map_v(dst),
            lhs: map_v(lhs),
            rhs: map_v(rhs),
        }),
        Inst::ShlImm { dst, src, shift } => b.emit(Inst::ShlImm {
            dst: map_v(dst),
            src: map_v(src),
            shift,
        }),
        Inst::SarImm { dst, src, shift } => b.emit(Inst::SarImm {
            dst: map_v(dst),
            src: map_v(src),
            shift,
        }),
        Inst::GuardTagEq {
            src,
            mask,
            expected,
        } => b.guard_tag_eq(map_v(src), mask, expected),
        Inst::GuardEq { lhs, rhs } => b.guard_eq(map_v(lhs), map_v(rhs)),
        Inst::GuardNotEq { lhs, rhs } => b.guard_ne(map_v(lhs), map_v(rhs)),
        Inst::Label(l) => b.bind_label(map_l(l)),
        Inst::Jump { target } => b.jump(map_l(target)),
        Inst::BranchLt {
            lhs,
            rhs,
            if_true,
            if_false,
        } => b.branch_lt(map_v(lhs), map_v(rhs), map_l(if_true), map_l(if_false)),
        Inst::BranchEq {
            lhs,
            rhs,
            if_true,
            if_false,
        } => b.branch_eq(map_v(lhs), map_v(rhs), map_l(if_true), map_l(if_false)),
        Inst::Select {
            dst,
            cond,
            lhs,
            rhs,
            if_true,
            if_false,
        } => b.emit(Inst::Select {
            dst: map_v(dst),
            cond,
            lhs: map_v(lhs),
            rhs: map_v(rhs),
            if_true: map_v(if_true),
            if_false: map_v(if_false),
        }),
        Inst::CallHelper {
            dst,
            helper_idx,
            arg0,
            arg1,
        } => b.emit(Inst::CallHelper {
            dst: map_v(dst),
            helper_idx,
            arg0: map_v(arg0),
            arg1: map_v(arg1),
        }),
        Inst::CallSlot {
            dst,
            slot_id,
            arg0,
            arg1,
        } => b.emit(Inst::CallSlot {
            dst: map_v(dst),
            slot_id,
            arg0: map_v(arg0),
            arg1: map_v(arg1),
        }),
        Inst::Reduce { cost } => b.reduce(cost),
        Inst::Ret { .. } => unreachable!(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Operand {
    Ssa(String),
    Imm(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IcmpPred {
    Eq,
    Ne,
    Slt,
    Sle,
    Sgt,
    Sge,
    Ult,
    Ule,
    Ugt,
    Uge,
}

#[derive(Clone, Debug)]
struct PhiNode {
    dst: String,
    incomings: Vec<(String, Operand)>,
}

#[derive(Clone, Debug)]
struct ParsedBlock {
    name: String,
    phis: Vec<PhiNode>,
    lines: Vec<String>,
    is_deopt: bool,
}

#[derive(Clone, Debug)]
struct ParsedFunction {
    name: String,
    params: Vec<String>,
    blocks: Vec<ParsedBlock>,
}

fn strip_comment(line: &str) -> &str {
    line.split(';').next().unwrap_or("").trim()
}

fn parse_operand(tok: &str) -> Result<Operand, LifterError> {
    let t = tok.trim().trim_end_matches(',');
    if let Some(name) = t.strip_prefix('%') {
        Ok(Operand::Ssa(name.to_string()))
    } else if t == "true" {
        Ok(Operand::Imm(1))
    } else if t == "false" || t == "null" {
        Ok(Operand::Imm(0))
    } else if let Ok(v) = t.parse::<i64>() {
        Ok(Operand::Imm(v))
    } else {
        Err(LifterError::ParseError(format!(
            "unsupported LLVM operand: {t}"
        )))
    }
}

fn parse_icmp_pred(s: &str) -> Result<IcmpPred, LifterError> {
    match s {
        "eq" => Ok(IcmpPred::Eq),
        "ne" => Ok(IcmpPred::Ne),
        "slt" => Ok(IcmpPred::Slt),
        "sle" => Ok(IcmpPred::Sle),
        "sgt" => Ok(IcmpPred::Sgt),
        "sge" => Ok(IcmpPred::Sge),
        "ult" => Ok(IcmpPred::Ult),
        "ule" => Ok(IcmpPred::Ule),
        "ugt" => Ok(IcmpPred::Ugt),
        "uge" => Ok(IcmpPred::Uge),
        other => Err(LifterError::UnsupportedInstruction(format!(
            "icmp predicate `{other}`"
        ))),
    }
}

fn extract_functions(llvm_ir: &str) -> Result<Vec<ParsedFunction>, LifterError> {
    let mut out = Vec::new();
    let lines: Vec<&str> = llvm_ir.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if !trimmed.starts_with("define ") {
            i += 1;
            continue;
        }
        let Some(at_pos) = trimmed.find('@') else {
            i += 1;
            continue;
        };
        let after_at = &trimmed[at_pos + 1..];
        let Some(open_paren) = after_at.find('(') else {
            return Err(LifterError::ParseError(trimmed.to_string()));
        };
        let name = after_at[..open_paren].to_string();
        let after_paren = &after_at[open_paren + 1..];
        let Some(close_paren) = after_paren.find(')') else {
            return Err(LifterError::ParseError(trimmed.to_string()));
        };
        let params_str = after_paren[..close_paren].trim();
        let mut params = Vec::new();
        if !params_str.is_empty() {
            for (idx, param) in params_str.split(',').enumerate() {
                let last = param.split_whitespace().last().unwrap_or("");
                let pname = last
                    .strip_prefix('%')
                    .map(ToString::to_string)
                    .unwrap_or_else(|| idx.to_string());
                params.push(pname);
            }
        }

        i += 1;
        let mut blocks: Vec<ParsedBlock> = Vec::new();
        let mut cur_name = params.len().to_string();
        let mut cur_phis: Vec<PhiNode> = Vec::new();
        let mut cur_lines: Vec<String> = Vec::new();

        while i < lines.len() {
            let raw = lines[i];
            let s = strip_comment(raw);
            i += 1;
            if s == "}" {
                if !cur_phis.is_empty() || !cur_lines.is_empty() || !blocks.is_empty() {
                    let is_deopt = cur_lines.iter().any(|l| l.contains("@__red_deopt"));
                    blocks.push(ParsedBlock {
                        name: cur_name,
                        phis: cur_phis,
                        lines: cur_lines,
                        is_deopt,
                    });
                }
                break;
            }
            if s.is_empty() {
                continue;
            }
            if !raw.starts_with(' ') && !raw.starts_with('\t') && s.ends_with(':') {
                if !cur_phis.is_empty() || !cur_lines.is_empty() {
                    let is_deopt = cur_lines.iter().any(|l| l.contains("@__red_deopt"));
                    blocks.push(ParsedBlock {
                        name: cur_name,
                        phis: cur_phis,
                        lines: cur_lines,
                        is_deopt,
                    });
                }
                cur_name = s.trim_end_matches(':').to_string();
                cur_phis = Vec::new();
                cur_lines = Vec::new();
                continue;
            }
            if let Some(phi) = try_parse_phi(s)? {
                cur_phis.push(phi);
            } else {
                cur_lines.push(s.to_string());
            }
        }

        out.push(ParsedFunction {
            name,
            params,
            blocks,
        });
    }

    Ok(out)
}

fn try_parse_phi(line: &str) -> Result<Option<PhiNode>, LifterError> {
    let Some((lhs, rhs)) = line.split_once(" = ") else {
        return Ok(None);
    };
    let rhs = rhs.trim();
    if !rhs.starts_with("phi ") {
        return Ok(None);
    }
    let dst = lhs
        .trim()
        .strip_prefix('%')
        .ok_or_else(|| LifterError::ParseError(line.to_string()))?
        .to_string();

    let mut incomings = Vec::new();
    let mut rest = rhs;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            return Err(LifterError::ParseError(line.to_string()));
        };
        let inside = after[..close].trim();
        let (val_s, bb_s) = inside
            .split_once(',')
            .ok_or_else(|| LifterError::ParseError(line.to_string()))?;
        let op = parse_operand(val_s)?;
        let bb = bb_s
            .trim()
            .strip_prefix('%')
            .ok_or_else(|| LifterError::ParseError(line.to_string()))?
            .to_string();
        incomings.push((bb, op));
        rest = &after[close + 1..];
    }

    Ok(Some(PhiNode { dst, incomings }))
}

struct LowerCtx<'a> {
    b: &'a mut IrBuilder,
    ssa_vregs: BTreeMap<String, VReg>,
    phi_vregs: BTreeMap<String, VReg>,
    block_map: BTreeMap<String, &'a ParsedBlock>,
    block_labels: BTreeMap<String, LabelId>,
    and_defs: BTreeMap<String, (Operand, i64)>,
    icmp_defs: BTreeMap<String, (IcmpPred, Operand, Operand)>,
}

impl<'a> LowerCtx<'a> {
    fn get_or_alloc_ssa(&mut self, name: &str) -> VReg {
        if let Some(&v) = self.ssa_vregs.get(name) {
            return v;
        }
        let v = self.b.new_vreg();
        self.ssa_vregs.insert(name.to_string(), v);
        v
    }

    fn resolve_operand(&mut self, op: &Operand) -> VReg {
        match op {
            Operand::Ssa(name) => self.get_or_alloc_ssa(name),
            Operand::Imm(val) => self.b.const_i64(*val),
        }
    }

    fn emit_xor(&mut self, lhs: VReg, rhs: VReg) -> VReg {
        let or_v = self.b.bit_or(lhs, rhs);
        let and_v = self.b.bit_and(lhs, rhs);
        self.b.sub(or_v, and_v)
    }

    fn normalize_icmp(pred: IcmpPred, lhs: VReg, rhs: VReg) -> (SelectCond, VReg, VReg, bool) {
        match pred {
            IcmpPred::Eq => (SelectCond::Eq, lhs, rhs, false),
            IcmpPred::Ne => (SelectCond::Ne, lhs, rhs, false),
            IcmpPred::Slt => (SelectCond::Lt, lhs, rhs, false),
            IcmpPred::Sgt => (SelectCond::Lt, rhs, lhs, false),
            IcmpPred::Sle => (SelectCond::Lt, rhs, lhs, true),
            IcmpPred::Sge => (SelectCond::Lt, lhs, rhs, true),
            IcmpPred::Ult => (SelectCond::Ult, lhs, rhs, false),
            IcmpPred::Ugt => (SelectCond::Ult, rhs, lhs, false),
            IcmpPred::Ule => (SelectCond::Ult, rhs, lhs, true),
            IcmpPred::Uge => (SelectCond::Ult, lhs, rhs, true),
        }
    }

    fn emit_phi_edge_moves(&mut self, from_bb: &str, to_bb: &str) {
        let Some(target) = self.block_map.get(to_bb).copied() else {
            return;
        };
        if target.phis.is_empty() {
            return;
        }
        let mut evaluated = Vec::with_capacity(target.phis.len());
        for phi in &target.phis {
            if let Some((_, inc)) = phi.incomings.iter().find(|(bb, _)| bb == from_bb) {
                let val_v = self.resolve_operand(inc);
                let dst_v = self.phi_vregs[&phi.dst];
                evaluated.push((dst_v, val_v));
            }
        }
        for (dst_v, val_v) in evaluated {
            self.b.mov(dst_v, val_v);
        }
    }

    fn emit_deopt_guard(&mut self, cond_op: &Operand, deopt_on_true: bool) {
        if let Operand::Ssa(cond_name) = cond_op {
            if let Some((pred, op1, op2)) = self.icmp_defs.get(cond_name).cloned() {
                if let (Operand::Ssa(masked_name), Operand::Imm(rhs_imm)) = (&op1, &op2) {
                    if matches!(pred, IcmpPred::Eq | IcmpPred::Ne) {
                        if let Some((src_op, mask_imm)) = self.and_defs.get(masked_name).cloned() {
                            let must_eq = (pred == IcmpPred::Eq) ^ deopt_on_true;
                            let src_v = self.resolve_operand(&src_op);
                            if must_eq {
                                self.b.guard_tag_eq(src_v, mask_imm as u64, *rhs_imm as u64);
                                return;
                            } else if (mask_imm as u64).count_ones() == 1 && *rhs_imm == 0 {
                                self.b.guard_tag_eq(src_v, mask_imm as u64, mask_imm as u64);
                                return;
                            } else {
                                let masked_v = self.get_or_alloc_ssa(masked_name);
                                let imm_v = self.b.const_i64(*rhs_imm);
                                self.b.guard_ne(masked_v, imm_v);
                                return;
                            }
                        }
                    }
                }
                if pred == IcmpPred::Sgt && op2 == Operand::Imm(-1) && !deopt_on_true {
                    let v = self.resolve_operand(&op1);
                    self.b.guard_tag_eq(v, 0x8000_0000_0000_0000, 0);
                    return;
                }
                if pred == IcmpPred::Slt && op2 == Operand::Imm(0) && deopt_on_true {
                    let v = self.resolve_operand(&op1);
                    self.b.guard_tag_eq(v, 0x8000_0000_0000_0000, 0);
                    return;
                }
                if matches!(pred, IcmpPred::Eq | IcmpPred::Ne) {
                    let must_eq = (pred == IcmpPred::Eq) ^ deopt_on_true;
                    let lhs_v = self.resolve_operand(&op1);
                    let rhs_v = self.resolve_operand(&op2);
                    if must_eq {
                        self.b.guard_eq(lhs_v, rhs_v);
                    } else {
                        self.b.guard_ne(lhs_v, rhs_v);
                    }
                    return;
                }
            }
        }
        let cond_v = self.resolve_operand(cond_op);
        let expected = self.b.const_i64(if deopt_on_true { 0 } else { 1 });
        self.b.guard_eq(cond_v, expected);
    }

    fn lower_instruction(&mut self, cur_bb: &str, line: &str) -> Result<(), LifterError> {
        if let Some(val_tok) = line.strip_prefix("ret ") {
            let parts: Vec<&str> = val_tok.split_whitespace().collect();
            if parts.len() < 2 {
                return Err(LifterError::ParseError(line.to_string()));
            }
            let op = parse_operand(parts[1])?;
            let v = self.resolve_operand(&op);
            self.b.ret(v);
            return Ok(());
        }

        if let Some(br_rest) = line.strip_prefix("br ") {
            let br_rest = br_rest.trim();
            if let Some(label_tok) = br_rest.strip_prefix("label ") {
                let target = label_tok
                    .trim()
                    .strip_prefix('%')
                    .ok_or_else(|| LifterError::ParseError(line.to_string()))?;
                self.emit_phi_edge_moves(cur_bb, target);
                let tgt_lbl = self.block_labels[target];
                self.b.jump(tgt_lbl);
                return Ok(());
            }
            // br i1 %cond, label %t, label %f
            let parts: Vec<&str> = br_rest.split(',').map(str::trim).collect();
            if parts.len() != 3 {
                return Err(LifterError::ParseError(line.to_string()));
            }
            let cond_tok = parts[0].split_whitespace().last().unwrap_or("");
            let cond_op = parse_operand(cond_tok)?;
            let t_bb = parts[1]
                .split_whitespace()
                .last()
                .and_then(|s| s.strip_prefix('%'))
                .ok_or_else(|| LifterError::ParseError(line.to_string()))?;
            let f_bb = parts[2]
                .split_whitespace()
                .last()
                .and_then(|s| s.strip_prefix('%'))
                .ok_or_else(|| LifterError::ParseError(line.to_string()))?;

            let t_deopt = self.block_map[t_bb].is_deopt;
            let f_deopt = self.block_map[f_bb].is_deopt;
            if t_deopt && !f_deopt {
                self.emit_deopt_guard(&cond_op, true);
                self.emit_phi_edge_moves(cur_bb, f_bb);
                let lbl = self.block_labels[f_bb];
                self.b.jump(lbl);
                return Ok(());
            }
            if f_deopt && !t_deopt {
                self.emit_deopt_guard(&cond_op, false);
                self.emit_phi_edge_moves(cur_bb, t_bb);
                let lbl = self.block_labels[t_bb];
                self.b.jump(lbl);
                return Ok(());
            }

            let cond_v = self.resolve_operand(&cond_op);
            let zero = self.b.const_i64(0);
            let t_has_phis = !self.block_map[t_bb].phis.is_empty();
            let f_has_phis = !self.block_map[f_bb].phis.is_empty();

            if !t_has_phis && !f_has_phis {
                let t_lbl = self.block_labels[t_bb];
                let f_lbl = self.block_labels[f_bb];
                self.b.branch_eq(cond_v, zero, f_lbl, t_lbl);
            } else {
                let edge_t = self.b.new_label();
                let edge_f = self.b.new_label();
                self.b.branch_eq(cond_v, zero, edge_f, edge_t);

                self.b.bind_label(edge_t);
                self.emit_phi_edge_moves(cur_bb, t_bb);
                let t_lbl = self.block_labels[t_bb];
                self.b.jump(t_lbl);

                self.b.bind_label(edge_f);
                self.emit_phi_edge_moves(cur_bb, f_bb);
                let f_lbl = self.block_labels[f_bb];
                self.b.jump(f_lbl);
            }
            return Ok(());
        }

        if line == "unreachable" || line.contains("@__red_deopt") {
            return Ok(());
        }

        let Some((lhs, rhs)) = line.split_once(" = ") else {
            return Err(LifterError::UnsupportedInstruction(line.to_string()));
        };
        let dst_name = lhs
            .trim()
            .strip_prefix('%')
            .ok_or_else(|| LifterError::ParseError(line.to_string()))?
            .to_string();
        let dst = self.get_or_alloc_ssa(&dst_name);
        let rhs = rhs.trim();

        if let Some(call_rest) = rhs
            .strip_prefix("tail call ")
            .or_else(|| rhs.strip_prefix("call "))
        {
            return self.lower_call(dst, call_rest, line);
        }

        let tokens: Vec<&str> = rhs.split_whitespace().collect();
        if tokens.is_empty() {
            return Err(LifterError::ParseError(line.to_string()));
        }

        match tokens[0] {
            "add" | "sub" | "mul" | "and" | "or" | "xor" | "shl" | "ashr" | "lshr" => {
                let opname = tokens[0];
                let mut pos = 1usize;
                while pos < tokens.len()
                    && matches!(tokens[pos], "nsw" | "nuw" | "exact" | "disjoint")
                {
                    pos += 1;
                }
                if pos + 2 >= tokens.len() {
                    return Err(LifterError::ParseError(line.to_string()));
                }
                let op1 = parse_operand(tokens[pos + 1])?;
                let op2 = parse_operand(tokens[pos + 2])?;
                if opname == "and" {
                    if let Operand::Imm(mask) = op2 {
                        self.and_defs.insert(dst_name, (op1.clone(), mask));
                    }
                }
                let lhs_v = self.resolve_operand(&op1);
                let rhs_v = self.resolve_operand(&op2);
                let res = match opname {
                    "add" => self.b.add(lhs_v, rhs_v),
                    "sub" => self.b.sub(lhs_v, rhs_v),
                    "mul" => self.b.mul(lhs_v, rhs_v),
                    "and" => self.b.bit_and(lhs_v, rhs_v),
                    "or" => self.b.bit_or(lhs_v, rhs_v),
                    "xor" => self.emit_xor(lhs_v, rhs_v),
                    "shl" => match op2 {
                        Operand::Imm(s) if (0..64).contains(&s) => self.b.shl_imm(lhs_v, s as u8),
                        _ => return Err(LifterError::UnsupportedInstruction(line.to_string())),
                    },
                    "ashr" => match op2 {
                        Operand::Imm(s) if (0..64).contains(&s) => self.b.sar_imm(lhs_v, s as u8),
                        _ => return Err(LifterError::UnsupportedInstruction(line.to_string())),
                    },
                    "lshr" => match op2 {
                        Operand::Imm(0) => lhs_v,
                        Operand::Imm(s) if (1..64).contains(&s) => {
                            let shifted = self.b.sar_imm(lhs_v, s as u8);
                            let mask = ((1u64 << (64 - s)) - 1) as i64;
                            let mask_v = self.b.const_i64(mask);
                            self.b.bit_and(shifted, mask_v)
                        }
                        _ => return Err(LifterError::UnsupportedInstruction(line.to_string())),
                    },
                    _ => unreachable!(),
                };
                self.b.mov(dst, res);
                Ok(())
            }
            "icmp" => {
                let mut pos = 1usize;
                if pos < tokens.len() && tokens[pos] == "samesign" {
                    pos += 1;
                }
                if pos + 3 >= tokens.len() {
                    return Err(LifterError::ParseError(line.to_string()));
                }
                let pred = parse_icmp_pred(tokens[pos])?;
                let op1 = parse_operand(tokens[pos + 2])?;
                let op2 = parse_operand(tokens[pos + 3])?;
                self.icmp_defs
                    .insert(dst_name, (pred, op1.clone(), op2.clone()));
                let lhs_v = self.resolve_operand(&op1);
                let rhs_v = self.resolve_operand(&op2);
                let one = self.b.const_i64(1);
                let zero = self.b.const_i64(0);
                let (sc, l, r, inv) = Self::normalize_icmp(pred, lhs_v, rhs_v);
                let (vt, vf) = if inv { (zero, one) } else { (one, zero) };
                let res = self.b.select(sc, l, r, vt, vf);
                self.b.mov(dst, res);
                Ok(())
            }
            "select" => {
                // select i1 %cond, i64 %t, i64 %f
                let parts: Vec<&str> = rhs.split(',').map(str::trim).collect();
                if parts.len() != 3 {
                    return Err(LifterError::ParseError(line.to_string()));
                }
                let c_op = parse_operand(parts[0].split_whitespace().last().unwrap_or(""))?;
                let t_op = parse_operand(parts[1].split_whitespace().last().unwrap_or(""))?;
                let f_op = parse_operand(parts[2].split_whitespace().last().unwrap_or(""))?;
                let t_v = self.resolve_operand(&t_op);
                let f_v = self.resolve_operand(&f_op);

                if let Operand::Ssa(cname) = &c_op {
                    if let Some((pred, op1, op2)) = self.icmp_defs.get(cname).cloned() {
                        let l_v = self.resolve_operand(&op1);
                        let r_v = self.resolve_operand(&op2);
                        let (sc, l, r, inv) = Self::normalize_icmp(pred, l_v, r_v);
                        let (vt, vf) = if inv { (f_v, t_v) } else { (t_v, f_v) };
                        let res = self.b.select(sc, l, r, vt, vf);
                        self.b.mov(dst, res);
                        return Ok(());
                    }
                }

                let c_v = self.resolve_operand(&c_op);
                let zero = self.b.const_i64(0);
                let res = self.b.select(SelectCond::Ne, c_v, zero, t_v, f_v);
                self.b.mov(dst, res);
                Ok(())
            }
            "zext" => {
                let mut pos = 1usize;
                if pos < tokens.len() && tokens[pos] == "nneg" {
                    pos += 1;
                }
                if pos + 1 >= tokens.len() {
                    return Err(LifterError::ParseError(line.to_string()));
                }
                let op = parse_operand(tokens[pos + 1])?;
                let v = self.resolve_operand(&op);
                self.b.mov(dst, v);
                Ok(())
            }
            "sext" => {
                if tokens.len() < 3 {
                    return Err(LifterError::ParseError(line.to_string()));
                }
                let op = parse_operand(tokens[2])?;
                let v = self.resolve_operand(&op);
                let zero = self.b.const_i64(0);
                let res = self.b.sub(zero, v);
                self.b.mov(dst, res);
                Ok(())
            }
            "trunc" => {
                if tokens.len() < 3 {
                    return Err(LifterError::ParseError(line.to_string()));
                }
                let op = parse_operand(tokens[2])?;
                let v = self.resolve_operand(&op);
                let one = self.b.const_i64(1);
                let res = self.b.bit_and(v, one);
                self.b.mov(dst, res);
                Ok(())
            }
            _ => Err(LifterError::UnsupportedInstruction(line.to_string())),
        }
    }

    fn lower_call(&mut self, dst: VReg, call_rest: &str, line: &str) -> Result<(), LifterError> {
        let Some(at_pos) = call_rest.find("@__red_call_helper(") else {
            return Err(LifterError::UnsupportedInstruction(line.to_string()));
        };
        let after = &call_rest[at_pos + "@__red_call_helper(".len()..];
        let Some(close) = after.find(')') else {
            return Err(LifterError::ParseError(line.to_string()));
        };
        let args: Vec<&str> = after[..close].split(',').map(str::trim).collect();
        if args.len() != 3 {
            return Err(LifterError::ParseError(line.to_string()));
        }
        let idx_tok = args[0].split_whitespace().last().unwrap_or("");
        let helper_idx = idx_tok
            .parse::<u16>()
            .map_err(|_| LifterError::ParseError(line.to_string()))?;
        let op0 = parse_operand(args[1].split_whitespace().last().unwrap_or(""))?;
        let op1 = parse_operand(args[2].split_whitespace().last().unwrap_or(""))?;
        let a0 = self.resolve_operand(&op0);
        let a1 = self.resolve_operand(&op1);
        let r = self.b.call_helper(helper_idx, a0, a1);
        self.b.mov(dst, r);
        Ok(())
    }
}

fn lower_function(pf: &ParsedFunction) -> Result<IrFunction, LifterError> {
    if pf.params.len() > 2 {
        return Err(LifterError::UnsupportedInstruction(format!(
            "{} has {} params (max 2)",
            pf.name,
            pf.params.len()
        )));
    }
    let mut b = IrBuilder::new();
    let mut ssa_vregs = BTreeMap::new();
    for (idx, pname) in pf.params.iter().enumerate() {
        let v = b.param(idx as u8);
        ssa_vregs.insert(pname.clone(), v);
    }

    let mut phi_vregs = BTreeMap::new();
    let mut block_map = BTreeMap::new();
    let mut block_labels = BTreeMap::new();

    for (bi, blk) in pf.blocks.iter().enumerate() {
        block_map.insert(blk.name.clone(), blk);
        if !blk.is_deopt && bi > 0 {
            block_labels.insert(blk.name.clone(), b.new_label());
        }
        for phi in &blk.phis {
            let v = b.new_vreg();
            phi_vregs.insert(phi.dst.clone(), v);
            ssa_vregs.insert(phi.dst.clone(), v);
        }
    }

    let mut ctx = LowerCtx {
        b: &mut b,
        ssa_vregs,
        phi_vregs,
        block_map,
        block_labels,
        and_defs: BTreeMap::new(),
        icmp_defs: BTreeMap::new(),
    };

    for (bi, blk) in pf.blocks.iter().enumerate() {
        if blk.is_deopt {
            continue;
        }
        if bi > 0 {
            let lbl = ctx.block_labels[&blk.name];
            ctx.b.bind_label(lbl);
        }
        for line in &blk.lines {
            ctx.lower_instruction(&blk.name, line)?;
        }
    }

    let raw = b.build()?;
    Ok(collapse_linear_labels(&raw))
}

/// Removes `Jump(L); Label(L)` pairs where `L` has a single branch/jump reference,
/// collapsing straight-line guard chains into 0-label blocks for `opt.rs` guard dedup.
fn collapse_linear_labels(func: &IrFunction) -> IrFunction {
    let mut insts = func.insts.clone();

    loop {
        let mut ref_counts = BTreeMap::<u16, usize>::new();
        for inst in &insts {
            match *inst {
                Inst::Jump { target } => *ref_counts.entry(target.0).or_default() += 1,
                Inst::BranchLt {
                    if_true, if_false, ..
                }
                | Inst::BranchEq {
                    if_true, if_false, ..
                } => {
                    *ref_counts.entry(if_true.0).or_default() += 1;
                    *ref_counts.entry(if_false.0).or_default() += 1;
                }
                _ => {}
            }
        }

        let mut changed = false;
        let mut next = Vec::with_capacity(insts.len());
        let mut i = 0usize;
        while i < insts.len() {
            if i + 1 < insts.len() {
                if let (Inst::Jump { target }, Inst::Label(lbl)) = (insts[i], insts[i + 1]) {
                    if target == lbl && ref_counts.get(&lbl.0).copied() == Some(1) {
                        i += 2;
                        changed = true;
                        continue;
                    }
                }
            }
            next.push(insts[i]);
            i += 1;
        }
        insts = next;
        if !changed {
            break;
        }
    }

    // Reindex remaining labels densely.
    let mut used = BTreeSet::new();
    for inst in &insts {
        if let Inst::Label(l) = *inst {
            used.insert(l.0);
        }
    }
    let remap: BTreeMap<u16, u16> = used
        .into_iter()
        .enumerate()
        .map(|(new_id, old_id)| (old_id, new_id as u16))
        .collect();
    let r = |l: LabelId| LabelId(remap[&l.0]);

    for inst in &mut insts {
        match inst {
            Inst::Label(l) => *l = r(*l),
            Inst::Jump { target } => *target = r(*target),
            Inst::BranchLt {
                if_true, if_false, ..
            }
            | Inst::BranchEq {
                if_true, if_false, ..
            } => {
                *if_true = r(*if_true);
                *if_false = r(*if_false);
            }
            _ => {}
        }
    }

    IrFunction {
        num_vregs: func.num_vregs,
        num_labels: remap.len() as u16,
        insts,
    }
}

fn lift_llvm_ir_module(prefix: &str, llvm_ir: &str) -> Result<RuntimeCatalog, LifterError> {
    let functions = extract_functions(llvm_ir)?;
    let prefix_underscore = format!("{prefix}_");
    let mut handlers = BTreeMap::new();
    let mut arities = BTreeMap::new();

    for pf in functions {
        let Some(op_name) = pf.name.strip_prefix(&prefix_underscore) else {
            continue;
        };
        let raw_ir = lower_function(&pf)?;
        let f1 = opt::fold_constants_and_identities(&raw_ir);
        let f2 = opt::propagate_copies_and_dedup_guards(&f1);
        let f3 = opt::eliminate_dead_code(&f2);
        let ir = opt::compact_vregs(&collapse_linear_labels(&f3));
        arities.insert(op_name.to_string(), pf.params.len());
        handlers.insert(op_name.to_string(), ir);
    }

    Ok(RuntimeCatalog {
        prefix: prefix.to_string(),
        handlers,
        arities,
    })
}
