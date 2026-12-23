use std::collections::{BTreeSet, HashMap, HashSet};

use crate::actor::{
    ACTOR_HELPER_ARR_EXTEND, ACTOR_HELPER_ARR_GET, ACTOR_HELPER_ARR_NEW, ACTOR_HELPER_ARR_PUSH,
    ACTOR_HELPER_ARR_SET, ACTOR_HELPER_ARR_SLICE, ACTOR_HELPER_BLOCK_CURRENT,
    ACTOR_HELPER_BLOCK_POP, ACTOR_HELPER_BLOCK_PUSH, ACTOR_HELPER_CLOSURE_CALL,
    ACTOR_HELPER_CLOSURE_ENV_GET, ACTOR_HELPER_CLOSURE_NEW, ACTOR_HELPER_CORO_TAKE_FRAME,
    ACTOR_HELPER_FRAME_POP, ACTOR_HELPER_FRAME_PUSH, ACTOR_HELPER_HAS_EXC, ACTOR_HELPER_HAS_KEY,
    ACTOR_HELPER_INCLUDE, ACTOR_HELPER_INDEX_GET, ACTOR_HELPER_INDEX_SET, ACTOR_HELPER_LEN,
    ACTOR_HELPER_MAP_DELETE, ACTOR_HELPER_MAP_GET, ACTOR_HELPER_MAP_MERGE, ACTOR_HELPER_MAP_NEW,
    ACTOR_HELPER_MAP_SET, ACTOR_HELPER_OBJ_GET_FIELD, ACTOR_HELPER_OBJ_GET_SLOT,
    ACTOR_HELPER_OBJ_SET_FIELD, ACTOR_HELPER_OBJ_SET_SLOT, ACTOR_HELPER_POP_ARG,
    ACTOR_HELPER_PUSH_ARG, ACTOR_HELPER_RAISE, ACTOR_HELPER_REGEX_MATCH_BOOL,
    ACTOR_HELPER_RESCUE_ENTER, ACTOR_HELPER_RESCUE_EXIT, ACTOR_HELPER_STR_FROM_SYM,
    ACTOR_HELPER_TAKE_EXC, ACTOR_HELPER_TYPE_OF, ACTOR_HELPER_VAL_EQ,
};
use crate::hash::SlotId;
use crate::ir::{Inst, IrBuilder, IrFunction, LabelId, VReg};
use crate::pkg::{IrRelocation, RelocKind};
use crate::value::{
    RED_FALSE, RED_NIL, RED_TRUE, RED_TYPE_RANGE, RED_TYPE_REGEX, RED_UNDEF, RedValue,
    intern_symbol, symbol_name,
};

use super::analysis::{ClosurePlan, FnSig, SlotLayout, compute_known_int_locals};
use super::ast::{
    AssignTarget, Block, Expr, FnDef, KwParamSpec, ParamSpec, Stmt, is_class_method_name,
};
use super::coro::{collect_all_locals_in_expr, collect_all_locals_in_stmts, stmts_contain_receive};
use super::lexer::RubyFrontendError;

#[derive(Clone)]
pub(super) struct LoopFrame {
    pub(super) next_label: LabelId,
    pub(super) break_label: LabelId,
    pub(super) rescue_depth: usize,
}

pub(super) struct FnLowerer<'a> {
    pub(super) layout: &'a SlotLayout,
    pub(super) b: IrBuilder,
    pub(super) locals: HashMap<String, VReg>,
    pub(super) boxed_locals: HashSet<String>,
    pub(super) known_ints: HashSet<String>,
    pub(super) var_classes: HashMap<String, String>,
    pub(super) current_class: Option<String>,
    pub(super) in_class_method: bool,
    pub(super) current_fn_params: Vec<ParamSpec>,
    pub(super) current_fn_kw_params: Vec<KwParamSpec>,
    pub(super) current_super_target: Option<String>,
    pub(super) loop_stack: Vec<LoopFrame>,
    pub(super) rescue_stack: Vec<LabelId>,
    ensure_stack: Vec<Vec<Stmt>>,
    pub(super) zero: VReg,
    pub(super) one_raw: VReg,
    pub(super) two_raw: VReg,
    pub(super) nil: VReg,
    pub(super) v_true: VReg,
    pub(super) v_false: VReg,
    pub(super) ret_val: VReg,
    pub(super) ret_label: LabelId,
    pub(super) coro_enabled: bool,
    pub(super) coro_locals: Vec<String>,
    coro_frame: Option<VReg>,
    coro_fresh_label: Option<LabelId>,
    coro_dispatch_label: Option<LabelId>,
    pub(super) coro_resume_points: Vec<(i64, LabelId, usize)>,
    relocs: Vec<IrRelocation>,
    pub(super) const_eval_depth: usize,
    in_closure: bool,
}

impl<'a> FnLowerer<'a> {
    pub(super) fn emit_sym_imm(&mut self, name: &str) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self
            .b
            .const_i64(RedValue::from_symbol(intern_symbol(name)).0);
        self.relocs.push(IrRelocation {
            inst_index: idx,
            kind: RelocKind::SymbolImm,
            target: name.to_string(),
        });
        v
    }

    pub(super) fn emit_sym_id_imm(&mut self, sym_id: u32) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self.b.const_i64(RedValue::from_symbol(sym_id).0);
        if let Some(name) = symbol_name(sym_id) {
            self.relocs.push(IrRelocation {
                inst_index: idx,
                kind: RelocKind::SymbolImm,
                target: name,
            });
        }
        v
    }

    pub(super) fn emit_class_shape_imm(&mut self, class_name: &str, shape_id: u32) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self.b.const_i64(RedValue::from_int(shape_id as i64).0);
        self.relocs.push(IrRelocation {
            inst_index: idx,
            kind: RelocKind::ClassShapeImm,
            target: class_name.to_string(),
        });
        v
    }

    fn slot_name_for_id(&self, slot_id: SlotId) -> Option<String> {
        self.layout
            .slot_names
            .iter()
            .zip(self.layout.slot_ids.iter())
            .find(|(_, &sid)| sid == slot_id)
            .map(|(n, _)| n.clone())
            .or_else(|| {
                self.layout
                    .slot_map
                    .iter()
                    .find(|(_, &sid)| sid == slot_id)
                    .map(|(n, _)| n.clone())
            })
    }

    pub(super) fn emit_slot_id_raw(&mut self, slot_id: SlotId) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self.b.const_i64(slot_id as i64);
        if let Some(target) = self.slot_name_for_id(slot_id) {
            self.relocs.push(IrRelocation {
                inst_index: idx,
                kind: RelocKind::SlotImmRaw,
                target,
            });
        }
        v
    }

    pub(super) fn emit_slot_id_fixnum(&mut self, slot_id: SlotId) -> VReg {
        let idx = self.b.next_inst_index();
        let v = self.b.const_i64(RedValue::from_int(slot_id as i64).0);
        if let Some(target) = self.slot_name_for_id(slot_id) {
            self.relocs.push(IrRelocation {
                inst_index: idx,
                kind: RelocKind::SlotImmFixnum,
                target,
            });
        }
        v
    }

    pub(super) fn new(layout: &'a SlotLayout, current_class: Option<String>) -> Self {
        let mut b = IrBuilder::new();
        let zero = b.const_i64(0);
        let one_raw = b.const_i64(1);
        let two_raw = b.const_i64(2);
        let nil = b.const_i64(RED_NIL);
        let v_true = b.const_i64(RED_TRUE);
        let v_false = b.const_i64(RED_FALSE);
        let ret_val = b.new_vreg();
        b.mov(ret_val, nil);
        let ret_label = b.new_label();
        Self {
            layout,
            b,
            locals: HashMap::new(),
            boxed_locals: HashSet::new(),
            known_ints: HashSet::new(),
            var_classes: HashMap::new(),
            current_class,
            in_class_method: false,
            current_fn_params: Vec::new(),
            current_fn_kw_params: Vec::new(),
            current_super_target: None,
            loop_stack: Vec::new(),
            rescue_stack: Vec::new(),
            ensure_stack: Vec::new(),
            zero,
            one_raw,
            two_raw,
            nil,
            v_true,
            v_false,
            ret_val,
            ret_label,
            coro_enabled: false,
            coro_locals: Vec::new(),
            coro_frame: None,
            coro_fresh_label: None,
            coro_dispatch_label: None,
            coro_resume_points: Vec::new(),
            relocs: Vec::new(),
            const_eval_depth: 0,
            in_closure: false,
        }
    }

    pub(super) fn resolve_const_expr(&self, name: &str) -> Option<&Expr> {
        if let Some(e) = self.layout.constants.get(name) {
            return Some(e);
        }
        if !name.contains("::") {
            if let Some(scope) = &self.current_class {
                let mut cur = scope.as_str();
                loop {
                    let cand = format!("{cur}::{name}");
                    if let Some(e) = self.layout.constants.get(&cand) {
                        return Some(e);
                    }
                    if let Some(pos) = cur.rfind("::") {
                        cur = &cur[..pos];
                    } else {
                        break;
                    }
                }
            }
        }
        None
    }

    pub(super) fn is_known_constant(&self, name: &str) -> bool {
        if self.resolve_const_expr(name).is_some()
            || self.layout.class_ancestors.contains_key(name)
        {
            return true;
        }
        matches!(
            name,
            "Object"
                | "Numeric"
                | "Integer"
                | "Float"
                | "String"
                | "Array"
                | "Hash"
                | "Symbol"
                | "NilClass"
                | "TrueClass"
                | "FalseClass"
                | "Proc"
                | "Range"
                | "Regexp"
                | "Actor"
                | "JSON"
                | "File"
                | "Dir"
                | "Time"
                | "NoMethodError"
                | "ArgumentError"
                | "RuntimeError"
                | "StandardError"
                | "TypeError"
        )
    }

    pub(super) fn begin_coroutine(&mut self, all_locals: Vec<String>) {
        self.coro_enabled = true;
        self.coro_locals = all_locals;
        for name in &self.coro_locals {
            let v = self.b.new_vreg();
            self.b.mov(v, self.nil);
            self.locals.insert(name.clone(), v);
        }
        let frame = self
            .b
            .call_helper(ACTOR_HELPER_CORO_TAKE_FRAME, self.zero, self.zero);
        let l_fresh = self.b.new_label();
        let l_dispatch = self.b.new_label();
        self.b.branch_eq(frame, self.nil, l_fresh, l_dispatch);
        self.b.bind_label(l_fresh);
        self.coro_frame = Some(frame);
        self.coro_fresh_label = Some(l_fresh);
        self.coro_dispatch_label = Some(l_dispatch);
    }

    fn get_or_alloc_local(&mut self, name: &str) -> VReg {
        if let Some(&v) = self.locals.get(name) {
            return v;
        }
        let v = self.b.new_vreg();
        self.b.mov(v, self.nil);
        self.locals.insert(name.to_string(), v);
        v
    }

    pub(super) fn read_local_var(&mut self, name: &str) -> Result<VReg, RubyFrontendError> {
        let Some(&v) = self.locals.get(name) else {
            return Err(RubyFrontendError::new(format!(
                "undefined local variable '{name}'"
            )));
        };
        if self.boxed_locals.contains(name) {
            Ok(self.b.call_helper(ACTOR_HELPER_ARR_GET, v, self.one_raw))
        } else {
            Ok(v)
        }
    }

    fn write_local_var(&mut self, name: &str, val: VReg) {
        if self.boxed_locals.contains(name) {
            let cell = self.locals[name];
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, val, self.zero);
            let _ = self.b.call_helper(ACTOR_HELPER_ARR_SET, cell, self.one_raw);
        } else {
            let dst = self.get_or_alloc_local(name);
            self.b.mov(dst, val);
        }
    }

    fn box_param(&mut self, name: &str, init_val: VReg) {
        let cell = self
            .b
            .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
        let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, cell, init_val);
        if self.coro_enabled {
            let dst = self.get_or_alloc_local(name);
            self.b.mov(dst, cell);
        } else {
            self.locals.insert(name.to_string(), cell);
        }
        self.boxed_locals.insert(name.to_string());
    }

    pub(super) fn prebox_locals(&mut self, vars: &HashSet<String>) {
        let mut sorted: Vec<&String> = vars.iter().collect();
        sorted.sort();
        for name in sorted {
            if name == "self" || self.boxed_locals.contains(name) {
                continue;
            }
            let init_v = self.locals.get(name.as_str()).copied().unwrap_or(self.nil);
            self.box_param(name, init_v);
        }
    }

    pub(super) fn resolve_slot_target(&self, name: &str) -> Result<SlotId, RubyFrontendError> {
        if let Some(sig) = self.layout.fn_sigs.get(name) {
            return Ok(sig.slot);
        }
        if let Some(sig) = self
            .layout
            .class_sigs
            .get(&(name.to_string(), "on_message".to_string()))
        {
            return Ok(sig.slot);
        }
        Err(RubyFrontendError::new(format!(
            "unknown actor handler/function ':{name}'"
        )))
    }

    pub(super) fn emit_unwind_check(&mut self) {
        let has_exc = self
            .b
            .call_helper(ACTOR_HELPER_HAS_EXC, self.zero, self.zero);
        let l_unwind = self.b.new_label();
        let l_ok = self.b.new_label();
        self.b.branch_eq(has_exc, self.v_true, l_unwind, l_ok);
        self.b.bind_label(l_unwind);
        if let Some(&l_catch) = self.rescue_stack.last() {
            self.b.jump(l_catch);
        } else {
            self.b.mov(self.ret_val, self.nil);
            self.b.jump(self.ret_label);
        }
        self.b.bind_label(l_ok);
    }

    pub(super) fn lower_args_with_splats(
        &mut self,
        args: &[Expr],
        kw_args: &[(String, Expr)],
    ) -> Result<(VReg, Option<VReg>), RubyFrontendError> {
        let pos_arr = self
            .b
            .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
        for a in args {
            if let Expr::Splat(inner) = a {
                let sv = self.lower_expr(inner)?;
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_EXTEND, pos_arr, sv);
            } else {
                let av = self.lower_expr(a)?;
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, pos_arr, av);
            }
        }
        let kw_map = if kw_args.is_empty() {
            None
        } else {
            let map = self
                .b
                .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
            for (k, v) in kw_args {
                if k == "**" {
                    let src_expr = match v {
                        Expr::DoubleSplat(inner) => inner.as_ref(),
                        other => other,
                    };
                    let hv = self.lower_expr(src_expr)?;
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_MERGE, map, hv);
                } else {
                    let ks = self.emit_sym_imm(k);
                    let vv = self.lower_expr(v)?;
                    let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, vv, self.zero);
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_SET, map, ks);
                }
            }
            Some(map)
        };
        Ok((pos_arr, kw_map))
    }

    pub(super) fn call_sig_slot_splat(
        &mut self,
        sig: &FnSig,
        fixed_self: Option<VReg>,
        pos_arr: VReg,
        kw_map: Option<VReg>,
        block_v: Option<VReg>,
    ) -> Result<VReg, RubyFrontendError> {
        let arr_len = self.b.call_helper(ACTOR_HELPER_LEN, pos_arr, self.zero);
        let v_undef = self.b.const_i64(RED_UNDEF);
        let mut all_params = Vec::with_capacity(
            sig.params.len()
                + usize::from(sig.has_rest)
                + sig.kw_params.len()
                + usize::from(sig.has_kw_rest),
        );
        for i in 0..sig.params.len() {
            let idx_v = self.b.const_i64(RedValue::from_int(i as i64).0);
            let slot_v = self.b.new_vreg();
            let l_get = self.b.new_label();
            let l_miss = self.b.new_label();
            let l_done = self.b.new_label();
            self.b.branch_lt(idx_v, arr_len, l_get, l_miss);
            self.b.bind_label(l_get);
            let ev = self.b.call_helper(ACTOR_HELPER_ARR_GET, pos_arr, idx_v);
            self.b.mov(slot_v, ev);
            self.b.jump(l_done);
            self.b.bind_label(l_miss);
            self.b.mov(slot_v, v_undef);
            self.b.jump(l_done);
            self.b.bind_label(l_done);
            all_params.push(slot_v);
        }
        if sig.has_rest {
            let start_v = self
                .b
                .const_i64(RedValue::from_int(sig.params.len() as i64).0);
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, self.nil, self.zero);
            let rest_v = self
                .b
                .call_helper(ACTOR_HELPER_ARR_SLICE, pos_arr, start_v);
            all_params.push(rest_v);
        }
        if !sig.kw_params.is_empty() || sig.has_kw_rest {
            let km = if let Some(m) = kw_map {
                m
            } else {
                self.b.call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero)
            };
            for kp in &sig.kw_params {
                let ks = self.emit_sym_imm(&kp.name);
                let has = self.b.call_helper(ACTOR_HELPER_HAS_KEY, km, ks);
                let kv = self.b.new_vreg();
                let l_hit = self.b.new_label();
                let l_miss = self.b.new_label();
                let l_done = self.b.new_label();
                self.b.branch_eq(has, self.v_true, l_hit, l_miss);
                self.b.bind_label(l_hit);
                let got = self.b.call_helper(ACTOR_HELPER_MAP_GET, km, ks);
                self.b.mov(kv, got);
                self.b.jump(l_done);
                self.b.bind_label(l_miss);
                self.b.mov(kv, v_undef);
                self.b.jump(l_done);
                self.b.bind_label(l_done);
                all_params.push(kv);
            }
            if sig.has_kw_rest {
                if sig.kw_params.is_empty() {
                    all_params.push(km);
                } else {
                    let rest_m = self
                        .b
                        .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_MERGE, rest_m, km);
                    for kp in &sig.kw_params {
                        let ks = self.emit_sym_imm(&kp.name);
                        let _ = self.b.call_helper(ACTOR_HELPER_MAP_DELETE, rest_m, ks);
                    }
                    all_params.push(rest_m);
                }
            }
        }
        let (a0, a1, extra_start) = if let Some(sv) = fixed_self {
            let arg1 = all_params.first().copied().unwrap_or(self.nil);
            (sv, arg1, 1usize)
        } else {
            let arg0 = all_params.first().copied().unwrap_or(self.nil);
            let arg1 = all_params.get(1).copied().unwrap_or(self.nil);
            (arg0, arg1, 2usize)
        };
        if all_params.len() > extra_start {
            for &extra in all_params[extra_start..].iter().rev() {
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, extra, self.zero);
            }
        }
        let blk_arg = block_v.unwrap_or(self.nil);
        let slot_v = self.emit_slot_id_raw(sig.slot);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_FRAME_PUSH, slot_v, self.zero);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_BLOCK_PUSH, blk_arg, self.zero);
        let res = self.b.call_slot(sig.slot, a0, a1);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_BLOCK_POP, self.zero, self.zero);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_FRAME_POP, self.zero, self.zero);
        self.emit_unwind_check();
        Ok(res)
    }

    pub(super) fn call_sig_slot(
        &mut self,
        label: &str,
        sig: &FnSig,
        fixed_self: Option<VReg>,
        user_args: &[VReg],
        kw_args: &[(String, VReg)],
        block_v: Option<VReg>,
    ) -> Result<VReg, RubyFrontendError> {
        if sig.is_coroutine {
            return Err(RubyFrontendError::new(format!(
                "cannot call coroutine function '{label}' synchronously; spawn it as an actor instead"
            )));
        }
        let min_a = sig.min_args();
        let max_a = sig.max_args();
        let mut all_params = Vec::with_capacity(
            max_a + usize::from(sig.has_rest) + sig.kw_params.len() + usize::from(sig.has_kw_rest),
        );

        if sig.has_rest || sig.has_kw_rest {
            if user_args.len() < min_a || (!sig.has_rest && user_args.len() > max_a) {
                return Err(RubyFrontendError::new(format!(
                    "wrong number of arguments for '{label}' (given {}, expected {}..={})",
                    user_args.len(),
                    min_a,
                    if sig.has_rest { "inf".to_string() } else { max_a.to_string() }
                )));
            }
            let fixed_take = user_args.len().min(max_a);
            all_params.extend_from_slice(&user_args[..fixed_take]);
            if all_params.len() < max_a {
                let v_undef = self.b.const_i64(RED_UNDEF);
                all_params.resize(max_a, v_undef);
            }
            if sig.has_rest {
                let rest_arr = self
                    .b
                    .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                for &extra in &user_args[fixed_take..] {
                    let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, rest_arr, extra);
                }
                all_params.push(rest_arr);
            }
            let mut kw_map_reg: Option<VReg> = None;
            let mut named_kw: HashMap<&str, VReg> = HashMap::new();
            for (k, v) in kw_args {
                if k == "**" {
                    let m = *kw_map_reg.get_or_insert_with(|| {
                        self.b
                            .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero)
                    });
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_MERGE, m, *v);
                } else if sig.kw_params.iter().any(|kp| kp.name == *k) {
                    named_kw.insert(k.as_str(), *v);
                } else if !sig.has_kw_rest {
                    return Err(RubyFrontendError::new(format!(
                        "unknown keyword argument ':{k}' for '{label}'"
                    )));
                }
            }
            if !sig.kw_params.is_empty() {
                let v_undef = self.b.const_i64(RED_UNDEF);
                for kp in &sig.kw_params {
                    if let Some(&kv) = named_kw.get(kp.name.as_str()) {
                        all_params.push(kv);
                    } else if let Some(m) = kw_map_reg {
                        let ks = self.emit_sym_imm(&kp.name);
                        let has = self.b.call_helper(ACTOR_HELPER_HAS_KEY, m, ks);
                        let kv = self.b.new_vreg();
                        let l_hit = self.b.new_label();
                        let l_miss = self.b.new_label();
                        let l_done = self.b.new_label();
                        self.b.branch_eq(has, self.v_true, l_hit, l_miss);
                        self.b.bind_label(l_hit);
                        let got = self.b.call_helper(ACTOR_HELPER_MAP_GET, m, ks);
                        self.b.mov(kv, got);
                        self.b.jump(l_done);
                        self.b.bind_label(l_miss);
                        self.b.mov(kv, v_undef);
                        self.b.jump(l_done);
                        self.b.bind_label(l_done);
                        all_params.push(kv);
                    } else if kp.default.is_some() {
                        all_params.push(v_undef);
                    } else {
                        return Err(RubyFrontendError::new(format!(
                            "missing required keyword ':{}' for '{label}'",
                            kp.name
                        )));
                    }
                }
            }
            if sig.has_kw_rest {
                let out_m = self
                    .b
                    .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
                for (k, v) in kw_args {
                    if k == "**" {
                        let _ = self.b.call_helper(ACTOR_HELPER_MAP_MERGE, out_m, *v);
                    } else if !sig.kw_params.iter().any(|kp| kp.name == *k) {
                        let ks = self.emit_sym_imm(k);
                        let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, *v, self.zero);
                        let _ = self.b.call_helper(ACTOR_HELPER_MAP_SET, out_m, ks);
                    }
                }
                for kp in &sig.kw_params {
                    let ks = self.emit_sym_imm(&kp.name);
                    let _ = self.b.call_helper(ACTOR_HELPER_MAP_DELETE, out_m, ks);
                }
                all_params.push(out_m);
            }
        } else if !sig.kw_params.is_empty() {
            if user_args.len() < min_a || user_args.len() > max_a {
                return Err(RubyFrontendError::new(format!(
                    "wrong number of arguments for '{label}' (given {}, expected {}..={})",
                    user_args.len(),
                    min_a,
                    max_a
                )));
            }
            let mut kw_map: HashMap<&str, VReg> = HashMap::with_capacity(kw_args.len());
            for (k, v) in kw_args {
                if !sig.kw_params.iter().any(|kp| kp.name == *k) {
                    return Err(RubyFrontendError::new(format!(
                        "unknown keyword argument ':{k}' for '{label}'"
                    )));
                }
                if kw_map.insert(k.as_str(), *v).is_some() {
                    return Err(RubyFrontendError::new(format!(
                        "duplicate keyword argument ':{k}' for '{label}'"
                    )));
                }
            }
            all_params.extend_from_slice(user_args);
            let mut undef_reg: Option<VReg> = None;
            let mut get_undef = |b: &mut IrBuilder| -> VReg {
                *undef_reg.get_or_insert_with(|| b.const_i64(RED_UNDEF))
            };
            if all_params.len() < max_a {
                let u = get_undef(&mut self.b);
                all_params.resize(max_a, u);
            }
            for kp in &sig.kw_params {
                if let Some(&kv) = kw_map.get(kp.name.as_str()) {
                    all_params.push(kv);
                } else if kp.default.is_some() {
                    let u = get_undef(&mut self.b);
                    all_params.push(u);
                } else {
                    return Err(RubyFrontendError::new(format!(
                        "missing required keyword ':{}' for '{label}'",
                        kp.name
                    )));
                }
            }
        } else if !kw_args.is_empty() {
            if user_args.len() + 1 < min_a || user_args.len() + 1 > max_a {
                return Err(RubyFrontendError::new(format!(
                    "wrong number of arguments for '{label}' (given {} positional + options hash, expected {}..={})",
                    user_args.len(),
                    min_a,
                    max_a
                )));
            }
            all_params.extend_from_slice(user_args);
            let opt_map = self
                .b
                .call_helper(ACTOR_HELPER_MAP_NEW, self.zero, self.zero);
            for (k, v) in kw_args {
                let ks = self.emit_sym_imm(k);
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, *v, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_MAP_SET, opt_map, ks);
            }
            all_params.push(opt_map);
            if all_params.len() < max_a {
                let v_undef = self.b.const_i64(RED_UNDEF);
                all_params.resize(max_a, v_undef);
            }
        } else {
            if user_args.len() < min_a || user_args.len() > max_a {
                return Err(RubyFrontendError::new(format!(
                    "wrong number of arguments for '{label}' (given {}, expected {}..={})",
                    user_args.len(),
                    min_a,
                    max_a
                )));
            }
            all_params.extend_from_slice(user_args);
            if all_params.len() < max_a {
                let v_undef = self.b.const_i64(RED_UNDEF);
                all_params.resize(max_a, v_undef);
            }
        }

        let (a0, a1, extra_start) = if let Some(sv) = fixed_self {
            let arg1 = all_params.first().copied().unwrap_or(self.nil);
            (sv, arg1, 1usize)
        } else {
            let arg0 = all_params.first().copied().unwrap_or(self.nil);
            let arg1 = all_params.get(1).copied().unwrap_or(self.nil);
            (arg0, arg1, 2usize)
        };

        if all_params.len() > extra_start {
            for &extra in all_params[extra_start..].iter().rev() {
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, extra, self.zero);
            }
        }

        let blk_arg = block_v.unwrap_or(self.nil);
        let slot_v = self.emit_slot_id_raw(sig.slot);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_FRAME_PUSH, slot_v, self.zero);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_BLOCK_PUSH, blk_arg, self.zero);
        let res = self.b.call_slot(sig.slot, a0, a1);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_BLOCK_POP, self.zero, self.zero);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_FRAME_POP, self.zero, self.zero);
        self.emit_unwind_check();
        Ok(res)
    }

    pub(super) fn lower_closure_alloc(&mut self, closure_id: usize) -> Result<VReg, RubyFrontendError> {
        let plan = &self.layout.closures[closure_id];
        let slot_id = self.layout.closure_slots[closure_id];
        let slot_v = self.emit_slot_id_fixnum(slot_id);
        let env_v = if plan.captures.is_empty() {
            self.nil
        } else {
            let arr = self
                .b
                .call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
            for cap in &plan.captures {
                let cap_v = *self.locals.get(cap).ok_or_else(|| {
                    RubyFrontendError::new(format!("missing captured variable '{cap}'"))
                })?;
                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, cap_v);
            }
            arr
        };
        Ok(self.b.call_helper(ACTOR_HELPER_CLOSURE_NEW, slot_v, env_v))
    }

    pub(super) fn eval_block_opt(
        &mut self,
        block: Option<&Block>,
        block_arg: Option<&Expr>,
    ) -> Result<Option<VReg>, RubyFrontendError> {
        if let Some(blk) = block {
            let cid = blk.closure_id.ok_or_else(|| {
                RubyFrontendError::new("internal error: missing closure_id on block")
            })?;
            Ok(Some(self.lower_closure_alloc(cid)?))
        } else if let Some(ba) = block_arg {
            Ok(Some(self.lower_expr(ba)?))
        } else {
            Ok(None)
        }
    }

    pub(super) fn call_closure_vreg(&mut self, closure_v: VReg, arg_regs: &[VReg]) -> VReg {
        for &a in arg_regs.iter().rev() {
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, a, self.zero);
        }
        let argc_v = self
            .b
            .const_i64(RedValue::from_int(arg_regs.len() as i64).0);
        let res = self
            .b
            .call_helper(ACTOR_HELPER_CLOSURE_CALL, closure_v, argc_v);
        self.emit_unwind_check();
        res
    }

    pub(super) fn intersect_var_classes(
        left: &HashMap<String, String>,
        right: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for (k, v) in left {
            if right.get(k) == Some(v) {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }

    pub(super) fn branch_on_ruby_truthy(&mut self, val: VReg, if_true: LabelId, if_false: LabelId) {
        let not_nil_mask = self.b.const_i64(!0x04i64);
        let masked = self.b.bit_and(val, not_nil_mask);
        self.b.branch_eq(masked, self.zero, if_false, if_true);
    }

    pub(super) fn emit_sym_str(&mut self, text: &str) -> VReg {
        let sym_v = self.emit_sym_imm(text);
        self.b
            .call_helper(ACTOR_HELPER_STR_FROM_SYM, sym_v, self.zero)
    }

    pub(super) fn emit_tag_pid(&mut self, raw_pid: VReg) -> VReg {
        let shifted = self.b.shl_imm(raw_pid, 6);
        let tag = self.b.const_i64(0x0E);
        self.b.bit_or(shifted, tag)
    }

    pub(super) fn infer_expr_class(&self, expr: &Expr) -> Option<String> {
        match expr {
            Expr::SelfRef => {
                if self.in_class_method {
                    None
                } else {
                    self.current_class.clone()
                }
            }
            Expr::Var(name) => self.var_classes.get(name).cloned(),
            Expr::NewObject { class_name, .. } => Some(class_name.clone()),
            Expr::Regex { .. } => Some("Regexp".to_string()),
            Expr::Lambda { .. } => Some("Proc".to_string()),
            _ => None,
        }
    }

    pub(super) fn lower_if(
        &mut self,
        cond: &Expr,
        then_body: &[Stmt],
        else_body: &[Stmt],
    ) -> Result<VReg, RubyFrontendError> {
        let l_then = self.b.new_label();
        let l_else = self.b.new_label();
        let l_end = self.b.new_label();
        let res = self.b.new_vreg();
        self.b.mov(res, self.nil);

        self.lower_cond_branch(cond, l_then, l_else)?;

        let before_vc = self.var_classes.clone();

        self.b.bind_label(l_then);
        let tv = self.lower_stmts(then_body)?;
        self.b.mov(res, tv);
        self.b.jump(l_end);
        let then_vc = std::mem::replace(&mut self.var_classes, before_vc);

        self.b.bind_label(l_else);
        if !else_body.is_empty() {
            let ev = self.lower_stmts(else_body)?;
            self.b.mov(res, ev);
        }
        self.b.jump(l_end);
        self.var_classes = Self::intersect_var_classes(&then_vc, &self.var_classes);

        self.b.bind_label(l_end);
        Ok(res)
    }

    pub(super) fn lower_case(
        &mut self,
        subject: &Expr,
        whens: &[(Vec<Expr>, Vec<Stmt>)],
        else_body: &[Stmt],
    ) -> Result<VReg, RubyFrontendError> {
        let subj_v = self.lower_expr(subject)?;
        let l_end = self.b.new_label();
        let res = self.b.new_vreg();
        self.b.mov(res, self.nil);

        let before_vc = self.var_classes.clone();
        let mut branch_vcs = Vec::with_capacity(whens.len() + 1);
        let range_tag = self.b.const_i64(RedValue::from_int(RED_TYPE_RANGE).0);
        let regex_tag = self.b.const_i64(RedValue::from_int(RED_TYPE_REGEX).0);

        for (patterns, body) in whens {
            let l_match = self.b.new_label();
            let l_next_when = self.b.new_label();
            for pat in patterns {
                let pv = self.lower_expr(pat)?;
                let matched = if matches!(pat, Expr::Range { .. }) {
                    self.b.call_helper(ACTOR_HELPER_INCLUDE, pv, subj_v)
                } else if matches!(pat, Expr::Regex { .. }) {
                    self.b.call_helper(ACTOR_HELPER_REGEX_MATCH_BOOL, subj_v, pv)
                } else if matches!(
                    pat,
                    Expr::Int(_)
                        | Expr::Float(_)
                        | Expr::Bool(_)
                        | Expr::Nil
                        | Expr::Sym(_)
                        | Expr::Const(_)
                        | Expr::Str(_)
                ) {
                    self.b.call_helper(ACTOR_HELPER_VAL_EQ, subj_v, pv)
                } else {
                    let tv = self.b.call_helper(ACTOR_HELPER_TYPE_OF, pv, self.zero);
                    let cmp = self.b.new_vreg();
                    let l_rng = self.b.new_label();
                    let l_not_rng = self.b.new_label();
                    let l_re = self.b.new_label();
                    let l_eq = self.b.new_label();
                    let l_chk = self.b.new_label();
                    self.b.branch_eq(tv, range_tag, l_rng, l_not_rng);
                    self.b.bind_label(l_rng);
                    let r_inc = self.b.call_helper(ACTOR_HELPER_INCLUDE, pv, subj_v);
                    self.b.mov(cmp, r_inc);
                    self.b.jump(l_chk);
                    self.b.bind_label(l_not_rng);
                    self.b.branch_eq(tv, regex_tag, l_re, l_eq);
                    self.b.bind_label(l_re);
                    let r_m = self.b.call_helper(ACTOR_HELPER_REGEX_MATCH_BOOL, subj_v, pv);
                    self.b.mov(cmp, r_m);
                    self.b.jump(l_chk);
                    self.b.bind_label(l_eq);
                    let e_eq = self.b.call_helper(ACTOR_HELPER_VAL_EQ, subj_v, pv);
                    self.b.mov(cmp, e_eq);
                    self.b.jump(l_chk);
                    self.b.bind_label(l_chk);
                    cmp
                };
                let l_miss = self.b.new_label();
                self.b.branch_eq(matched, self.v_true, l_match, l_miss);
                self.b.bind_label(l_miss);
            }
            self.b.jump(l_next_when);

            self.b.bind_label(l_match);
            self.var_classes = before_vc.clone();
            let bv = self.lower_stmts(body)?;
            self.b.mov(res, bv);
            self.b.jump(l_end);
            branch_vcs.push(self.var_classes.clone());

            self.b.bind_label(l_next_when);
        }

        self.var_classes = before_vc;
        if !else_body.is_empty() {
            let ev = self.lower_stmts(else_body)?;
            self.b.mov(res, ev);
        }
        self.b.jump(l_end);
        branch_vcs.push(self.var_classes.clone());

        let mut merged = branch_vcs.remove(0);
        for bvc in branch_vcs {
            merged = Self::intersect_var_classes(&merged, &bvc);
        }
        self.var_classes = merged;

        self.b.bind_label(l_end);
        Ok(res)
    }

    pub(super) fn lower_begin(
        &mut self,
        body: &[Stmt],
        rescue_var: Option<&str>,
        rescue_body: &[Stmt],
        ensure_body: &[Stmt],
    ) -> Result<VReg, RubyFrontendError> {
        let has_rescue = rescue_var.is_some() || !rescue_body.is_empty();
        if !has_rescue && ensure_body.is_empty() {
            return self.lower_stmts(body);
        }

        let res = self.b.new_vreg();
        self.b.mov(res, self.nil);
        let l_catch = self.b.new_label();
        let l_after_rescue = self.b.new_label();
        let l_done = self.b.new_label();

        let _ = self
            .b
            .call_helper(ACTOR_HELPER_RESCUE_ENTER, self.zero, self.zero);
        self.rescue_stack.push(l_catch);
        self.ensure_stack.push(ensure_body.to_vec());

        let before_vc = self.var_classes.clone();
        let bv = self.lower_stmts(body)?;
        self.b.mov(res, bv);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
        self.b.jump(l_after_rescue);

        self.rescue_stack.pop();
        let body_vc = std::mem::replace(&mut self.var_classes, before_vc.clone());

        self.b.bind_label(l_catch);
        let _ = self
            .b
            .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
        if has_rescue {
            let exc_v = self
                .b
                .call_helper(ACTOR_HELPER_TAKE_EXC, self.zero, self.zero);
            if let Some(vname) = rescue_var {
                self.write_local_var(vname, exc_v);
                self.var_classes.remove(vname);
            }
            let rv = self.lower_stmts(rescue_body)?;
            self.b.mov(res, rv);
            self.b.jump(l_after_rescue);
            self.var_classes = Self::intersect_var_classes(&body_vc, &self.var_classes);
        } else {
            // Ensure-only exception path: run ensure_body then propagate exception outward
            self.ensure_stack.pop();
            if !ensure_body.is_empty() {
                let _ = self.lower_stmts(ensure_body)?;
            }
            if let Some(&outer_catch) = self.rescue_stack.last() {
                self.b.jump(outer_catch);
            } else {
                let exc_v = self
                    .b
                    .call_helper(ACTOR_HELPER_TAKE_EXC, self.zero, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_RAISE, exc_v, self.zero);
                self.b.mov(self.ret_val, self.nil);
                self.b.jump(self.ret_label);
            }
            // Re-push for normal pop below
            self.ensure_stack.push(ensure_body.to_vec());
            self.var_classes = Self::intersect_var_classes(&body_vc, &before_vc);
        }

        self.b.bind_label(l_after_rescue);
        self.ensure_stack.pop();
        if !ensure_body.is_empty() {
            let _ = self.lower_stmts(ensure_body)?;
        }
        self.b.jump(l_done);
        self.b.bind_label(l_done);
        Ok(res)
    }

    fn read_ivar_on(&mut self, self_v: VReg, name: &str) -> VReg {
        if let Some(slot_idx) = self.current_ivar_slot(name) {
            let slot_v = self.b.const_i64(RedValue::from_int(slot_idx as i64).0);
            self.b
                .call_helper(ACTOR_HELPER_OBJ_GET_SLOT, self_v, slot_v)
        } else {
            let fld = self.emit_sym_imm(name);
            self.b.call_helper(ACTOR_HELPER_OBJ_GET_FIELD, self_v, fld)
        }
    }

    fn write_ivar_on(&mut self, self_v: VReg, name: &str, rv: VReg) {
        if let Some(slot_idx) = self.current_ivar_slot(name) {
            let slot_v = self.b.const_i64(RedValue::from_int(slot_idx as i64).0);
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, rv, self.zero);
            let _ = self
                .b
                .call_helper(ACTOR_HELPER_OBJ_SET_SLOT, self_v, slot_v);
        } else {
            let fld = self.emit_sym_imm(name);
            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, rv, self.zero);
            let _ = self.b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, self_v, fld);
        }
    }

    fn lower_stmt(&mut self, stmt: &Stmt) -> Result<VReg, RubyFrontendError> {
        match stmt {
            Stmt::Assign { name, value } => {
                if let Some(cls) = self.infer_expr_class(value) {
                    self.var_classes.insert(name.clone(), cls);
                } else {
                    self.var_classes.remove(name);
                }
                let rv = self.lower_expr(value)?;
                self.write_local_var(name, rv);
                Ok(rv)
            }
            Stmt::MultiAssign { targets, values } => {
                // Evaluate ALL RHS expressions into fresh temps first so swaps like `a, b = b, a` are atomic.
                let mut rhs_regs = Vec::with_capacity(values.len());
                for v in values {
                    let raw = self.lower_expr(v)?;
                    let tmp = self.b.new_vreg();
                    self.b.mov(tmp, raw);
                    rhs_regs.push(tmp);
                }
                let write_target = |this: &mut Self, t: &AssignTarget, rv: VReg| -> Result<(), RubyFrontendError> {
                    match t {
                        AssignTarget::Local(n) | AssignTarget::SplatLocal(n) => {
                            this.var_classes.remove(n);
                            this.write_local_var(n, rv);
                        }
                        AssignTarget::Ivar(n) | AssignTarget::SplatIvar(n) => {
                            let self_v = *this
                                .locals
                                .get("self")
                                .ok_or_else(|| RubyFrontendError::new("ivar assignment outside instance method"))?;
                            if let Some(slot_idx) = this.current_ivar_slot(n) {
                                let slot_v = this.b.const_i64(RedValue::from_int(slot_idx as i64).0);
                                let _ = this.b.call_helper(ACTOR_HELPER_PUSH_ARG, rv, this.zero);
                                let _ = this.b.call_helper(ACTOR_HELPER_OBJ_SET_SLOT, self_v, slot_v);
                            } else {
                                let fld = this.emit_sym_imm(n);
                                let _ = this.b.call_helper(ACTOR_HELPER_PUSH_ARG, rv, this.zero);
                                let _ = this.b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, self_v, fld);
                            }
                        }
                        AssignTarget::Discard | AssignTarget::SplatDiscard => {}
                    }
                    Ok(())
                };
                let splat_pos = targets.iter().position(|t| {
                    matches!(
                        t,
                        AssignTarget::SplatLocal(_)
                            | AssignTarget::SplatIvar(_)
                            | AssignTarget::SplatDiscard
                    )
                });
                if rhs_regs.len() == 1 {
                    let rhs = rhs_regs[0];
                    let arr_tag = self
                        .b
                        .const_i64(RedValue::from_int(crate::value::RED_TYPE_ARRAY).0);
                    let tv = self.b.call_helper(ACTOR_HELPER_TYPE_OF, rhs, self.zero);
                    let l_arr = self.b.new_label();
                    let l_scalar = self.b.new_label();
                    let l_done = self.b.new_label();
                    self.b.branch_eq(tv, arr_tag, l_arr, l_scalar);

                    self.b.bind_label(l_arr);
                    let len_v = self.b.call_helper(ACTOR_HELPER_LEN, rhs, self.zero);
                    match splat_pos {
                        None => {
                            for (i, t) in targets.iter().enumerate() {
                                let idx_v = self.b.const_i64(RedValue::from_int(i as i64).0);
                                let val_v = self.b.new_vreg();
                                let l_ok = self.b.new_label();
                                let l_nil = self.b.new_label();
                                let l_next = self.b.new_label();
                                self.b.branch_lt(idx_v, len_v, l_ok, l_nil);
                                self.b.bind_label(l_ok);
                                let ev = self.b.call_helper(ACTOR_HELPER_ARR_GET, rhs, idx_v);
                                self.b.mov(val_v, ev);
                                self.b.jump(l_next);
                                self.b.bind_label(l_nil);
                                self.b.mov(val_v, self.nil);
                                self.b.jump(l_next);
                                self.b.bind_label(l_next);
                                write_target(self, t, val_v)?;
                            }
                        }
                        Some(s) => {
                            let after = targets.len() - s - 1;
                            for (i, t) in targets[..s].iter().enumerate() {
                                let idx_v = self.b.const_i64(RedValue::from_int(i as i64).0);
                                let val_v = self.b.new_vreg();
                                let l_ok = self.b.new_label();
                                let l_nil = self.b.new_label();
                                let l_next = self.b.new_label();
                                self.b.branch_lt(idx_v, len_v, l_ok, l_nil);
                                self.b.bind_label(l_ok);
                                let ev = self.b.call_helper(ACTOR_HELPER_ARR_GET, rhs, idx_v);
                                self.b.mov(val_v, ev);
                                self.b.jump(l_next);
                                self.b.bind_label(l_nil);
                                self.b.mov(val_v, self.nil);
                                self.b.jump(l_next);
                                self.b.bind_label(l_next);
                                write_target(self, t, val_v)?;
                            }
                            let s_v = self.b.const_i64(RedValue::from_int(s as i64).0);
                            let end_v = if after == 0 {
                                self.nil
                            } else {
                                let after_raw = self.b.const_i64(RedValue::from_int(after as i64).0);
                                let diff = self.b.sub(len_v, after_raw);
                                let raw_end = self.b.add(diff, self.one_raw);
                                let clamped = self.b.new_vreg();
                                let l_keep = self.b.new_label();
                                let l_clamp = self.b.new_label();
                                let l_cdone = self.b.new_label();
                                self.b.branch_lt(raw_end, s_v, l_clamp, l_keep);
                                self.b.bind_label(l_clamp);
                                self.b.mov(clamped, s_v);
                                self.b.jump(l_cdone);
                                self.b.bind_label(l_keep);
                                self.b.mov(clamped, raw_end);
                                self.b.jump(l_cdone);
                                self.b.bind_label(l_cdone);
                                clamped
                            };
                            let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, end_v, self.zero);
                            let slice_v = self.b.call_helper(ACTOR_HELPER_ARR_SLICE, rhs, s_v);
                            write_target(self, &targets[s], slice_v)?;
                            for (j, t) in targets[s + 1..].iter().enumerate() {
                                let off = (after - j) as i64;
                                let off_raw = self.b.const_i64(RedValue::from_int(off).0);
                                let diff = self.b.sub(len_v, off_raw);
                                let idx_v = self.b.add(diff, self.one_raw);
                                let val_v = self.b.new_vreg();
                                let l_ok = self.b.new_label();
                                let l_nil = self.b.new_label();
                                let l_next = self.b.new_label();
                                self.b.branch_lt(idx_v, s_v, l_nil, l_ok);
                                self.b.bind_label(l_ok);
                                let ev = self.b.call_helper(ACTOR_HELPER_ARR_GET, rhs, idx_v);
                                self.b.mov(val_v, ev);
                                self.b.jump(l_next);
                                self.b.bind_label(l_nil);
                                self.b.mov(val_v, self.nil);
                                self.b.jump(l_next);
                                self.b.bind_label(l_next);
                                write_target(self, t, val_v)?;
                            }
                        }
                    }
                    self.b.jump(l_done);

                    self.b.bind_label(l_scalar);
                    for (i, t) in targets.iter().enumerate() {
                        let is_sp = matches!(
                            t,
                            AssignTarget::SplatLocal(_)
                                | AssignTarget::SplatIvar(_)
                                | AssignTarget::SplatDiscard
                        );
                        let val_v = if is_sp {
                            let arr = self.b.call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                            if i == 0 {
                                let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, rhs);
                            }
                            arr
                        } else if i == 0 {
                            rhs
                        } else {
                            self.nil
                        };
                        write_target(self, t, val_v)?;
                    }
                    self.b.jump(l_done);
                    self.b.bind_label(l_done);
                    Ok(rhs)
                } else {
                    match splat_pos {
                        None => {
                            for (i, t) in targets.iter().enumerate() {
                                let rv = rhs_regs.get(i).copied().unwrap_or(self.nil);
                                write_target(self, t, rv)?;
                            }
                        }
                        Some(s) => {
                            let after = targets.len() - s - 1;
                            for (i, t) in targets[..s].iter().enumerate() {
                                let rv = rhs_regs.get(i).copied().unwrap_or(self.nil);
                                write_target(self, t, rv)?;
                            }
                            let splat_end = rhs_regs.len().saturating_sub(after).max(s);
                            let arr = self.b.call_helper(ACTOR_HELPER_ARR_NEW, self.zero, self.zero);
                            if s < rhs_regs.len() {
                                for &ev in &rhs_regs[s..splat_end.min(rhs_regs.len())] {
                                    let _ = self.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, ev);
                                }
                            }
                            write_target(self, &targets[s], arr)?;
                            for (j, t) in targets[s + 1..].iter().enumerate() {
                                let r_idx = splat_end + j;
                                let rv = rhs_regs.get(r_idx).copied().unwrap_or(self.nil);
                                write_target(self, t, rv)?;
                            }
                        }
                    }
                    Ok(rhs_regs.first().copied().unwrap_or(self.nil))
                }
            }
            Stmt::CompoundAssign { name, op, value } => {
                let lhs_v = self.read_local_var(name)?;
                let rhs_v = self.lower_expr(value)?;
                let lhs_hint = Expr::Var(name.clone());
                let res = self.lower_binop(*op, lhs_v, rhs_v, Some((&lhs_hint, value)))?;
                self.var_classes.remove(name);
                self.write_local_var(name, res);
                Ok(res)
            }
            Stmt::OrAssign { name, value } | Stmt::AndAssign { name, value } => {
                let is_or = matches!(stmt, Stmt::OrAssign { .. });
                if !self.locals.contains_key(name) {
                    if is_or {
                        if let Some(cls) = self.infer_expr_class(value) {
                            self.var_classes.insert(name.clone(), cls);
                        } else {
                            self.var_classes.remove(name);
                        }
                        let rv = self.lower_expr(value)?;
                        self.write_local_var(name, rv);
                        Ok(rv)
                    } else {
                        self.var_classes.remove(name);
                        self.write_local_var(name, self.nil);
                        Ok(self.nil)
                    }
                } else {
                    let cur = self.read_local_var(name)?;
                    let out = self.b.new_vreg();
                    self.b.mov(out, cur);
                    let l_keep = self.b.new_label();
                    let l_assign = self.b.new_label();
                    let l_done = self.b.new_label();
                    if is_or {
                        self.branch_on_ruby_truthy(cur, l_keep, l_assign);
                    } else {
                        self.branch_on_ruby_truthy(cur, l_assign, l_keep);
                    }
                    self.b.bind_label(l_keep);
                    self.b.jump(l_done);

                    let before_vc = self.var_classes.clone();
                    self.b.bind_label(l_assign);
                    if let Some(cls) = self.infer_expr_class(value) {
                        self.var_classes.insert(name.clone(), cls);
                    } else {
                        self.var_classes.remove(name);
                    }
                    let rv = self.lower_expr(value)?;
                    self.write_local_var(name, rv);
                    self.b.mov(out, rv);
                    self.b.jump(l_done);

                    self.var_classes = Self::intersect_var_classes(&before_vc, &self.var_classes);
                    self.b.bind_label(l_done);
                    Ok(out)
                }
            }
            Stmt::IvarAssign { name, value } => {
                let Some(&self_v) = self.locals.get("self") else {
                    return Err(RubyFrontendError::new(format!(
                        "instance variable {name} used outside class method"
                    )));
                };
                let rv = self.lower_expr(value)?;
                self.write_ivar_on(self_v, name, rv);
                Ok(rv)
            }
            Stmt::IvarCompoundAssign { name, op, value } => {
                let Some(&self_v) = self.locals.get("self") else {
                    return Err(RubyFrontendError::new(format!(
                        "instance variable {name} used outside class method"
                    )));
                };
                let cur = self.read_ivar_on(self_v, name);
                let rhs = self.lower_expr(value)?;
                let res = self.lower_binop(*op, cur, rhs, None)?;
                self.write_ivar_on(self_v, name, res);
                Ok(res)
            }
            Stmt::IvarOrAssign { name, value } | Stmt::IvarAndAssign { name, value } => {
                let is_or = matches!(stmt, Stmt::IvarOrAssign { .. });
                let Some(&self_v) = self.locals.get("self") else {
                    return Err(RubyFrontendError::new(format!(
                        "instance variable {name} used outside class method"
                    )));
                };
                let cur = self.read_ivar_on(self_v, name);
                let out = self.b.new_vreg();
                self.b.mov(out, cur);
                let l_keep = self.b.new_label();
                let l_assign = self.b.new_label();
                let l_done = self.b.new_label();
                if is_or {
                    self.branch_on_ruby_truthy(cur, l_keep, l_assign);
                } else {
                    self.branch_on_ruby_truthy(cur, l_assign, l_keep);
                }
                self.b.bind_label(l_keep);
                self.b.jump(l_done);

                self.b.bind_label(l_assign);
                let rv = self.lower_expr(value)?;
                self.write_ivar_on(self_v, name, rv);
                self.b.mov(out, rv);
                self.b.jump(l_done);

                self.b.bind_label(l_done);
                Ok(out)
            }
            Stmt::IndexAssign { target, key, value } => {
                let tv = self.lower_expr(target)?;
                let kv = self.lower_expr(key)?;
                let vv = self.lower_expr(value)?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, vv, self.zero);
                Ok(self.b.call_helper(ACTOR_HELPER_INDEX_SET, tv, kv))
            }
            Stmt::IndexOrAssign { target, key, value }
            | Stmt::IndexAndAssign { target, key, value } => {
                let is_or = matches!(stmt, Stmt::IndexOrAssign { .. });
                let tv = self.lower_expr(target)?;
                let kv = self.lower_expr(key)?;
                let cur = self.b.call_helper(ACTOR_HELPER_INDEX_GET, tv, kv);
                let out = self.b.new_vreg();
                self.b.mov(out, cur);
                let l_keep = self.b.new_label();
                let l_assign = self.b.new_label();
                let l_done = self.b.new_label();
                if is_or {
                    self.branch_on_ruby_truthy(cur, l_keep, l_assign);
                } else {
                    self.branch_on_ruby_truthy(cur, l_assign, l_keep);
                }
                self.b.bind_label(l_keep);
                self.b.jump(l_done);

                self.b.bind_label(l_assign);
                let vv = self.lower_expr(value)?;
                let _ = self.b.call_helper(ACTOR_HELPER_PUSH_ARG, vv, self.zero);
                let _ = self.b.call_helper(ACTOR_HELPER_INDEX_SET, tv, kv);
                self.b.mov(out, vv);
                self.b.jump(l_done);

                self.b.bind_label(l_done);
                Ok(out)
            }
            Stmt::AttrOrAssign {
                receiver,
                method,
                value,
            }
            | Stmt::AttrAndAssign {
                receiver,
                method,
                value,
            } => {
                let is_or = matches!(stmt, Stmt::AttrOrAssign { .. });
                let recv_class = self.infer_expr_class(receiver);
                let rv = self.lower_expr(receiver)?;
                let cur = self.lower_method_call_on_vreg(
                    recv_class.clone(),
                    rv,
                    method,
                    &[],
                    &[],
                    None,
                    None,
                )?;
                let out = self.b.new_vreg();
                self.b.mov(out, cur);
                let l_keep = self.b.new_label();
                let l_assign = self.b.new_label();
                let l_done = self.b.new_label();
                if is_or {
                    self.branch_on_ruby_truthy(cur, l_keep, l_assign);
                } else {
                    self.branch_on_ruby_truthy(cur, l_assign, l_keep);
                }
                self.b.bind_label(l_keep);
                self.b.jump(l_done);

                self.b.bind_label(l_assign);
                let vv = self.lower_expr(value)?;
                let set_name = format!("{method}=");
                let _ = self.dispatch_user_method(recv_class, rv, &set_name, &[vv], &[], None)?;
                self.b.mov(out, vv);
                self.b.jump(l_done);

                self.b.bind_label(l_done);
                Ok(out)
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => self.lower_if(cond, then_body, else_body),
            Stmt::While { cond, body } => {
                let l_head = self.b.new_label();
                let l_body = self.b.new_label();
                let l_exit = self.b.new_label();
                let before_vc = self.var_classes.clone();

                self.b.bind_label(l_head);
                self.lower_cond_branch(cond, l_body, l_exit)?;

                self.b.bind_label(l_body);
                self.loop_stack.push(LoopFrame {
                    next_label: l_head,
                    break_label: l_exit,
                    rescue_depth: self.rescue_stack.len(),
                });
                let _ = self.lower_stmts(body)?;
                self.loop_stack.pop();
                self.b.jump(l_head);

                self.var_classes = Self::intersect_var_classes(&before_vc, &self.var_classes);
                self.b.bind_label(l_exit);
                Ok(self.nil)
            }
            Stmt::Break => {
                let frame = self
                    .loop_stack
                    .last()
                    .cloned()
                    .ok_or_else(|| RubyFrontendError::new("'break' used outside loop"))?;
                for _ in frame.rescue_depth..self.rescue_stack.len() {
                    let _ = self
                        .b
                        .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
                }
                self.b.jump(frame.break_label);
                Ok(self.nil)
            }
            Stmt::Next => {
                let Some(frame) = self.loop_stack.last().cloned() else {
                    if self.in_closure {
                        self.b.mov(self.ret_val, self.nil);
                        self.b.jump(self.ret_label);
                        return Ok(self.nil);
                    }
                    return Err(RubyFrontendError::new("'next' used outside loop"));
                };
                for _ in frame.rescue_depth..self.rescue_stack.len() {
                    let _ = self
                        .b
                        .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
                }
                self.b.jump(frame.next_label);
                Ok(self.nil)
            }
            Stmt::Raise(expr) => {
                let msg = self.lower_expr(expr)?;
                let _ = self.b.call_helper(ACTOR_HELPER_RAISE, msg, self.zero);
                self.emit_unwind_check();
                Ok(self.nil)
            }
            Stmt::Return(expr) => {
                let rv = match expr {
                    Some(e) => self.lower_expr(e)?,
                    None => self.nil,
                };
                self.b.mov(self.ret_val, rv);
                let rescue_depth = self.rescue_stack.len();
                for _ in 0..rescue_depth {
                    let _ = self
                        .b
                        .call_helper(ACTOR_HELPER_RESCUE_EXIT, self.zero, self.zero);
                }
                let saved_ensures: Vec<Vec<Stmt>> = self.ensure_stack.drain(..).collect();
                let saved_rescues: Vec<LabelId> = self.rescue_stack.drain(..).collect();
                for ens in saved_ensures.iter().rev() {
                    if !ens.is_empty() {
                        let _ = self.lower_stmts(ens)?;
                    }
                }
                self.ensure_stack = saved_ensures;
                self.rescue_stack = saved_rescues;
                self.b.jump(self.ret_label);
                Ok(rv)
            }
            Stmt::Expr(e) => self.lower_expr(e),
        }
    }

    pub(super) fn lower_stmts(&mut self, stmts: &[Stmt]) -> Result<VReg, RubyFrontendError> {
        let mut last = self.nil;
        for s in stmts {
            last = self.lower_stmt(s)?;
        }
        Ok(last)
    }


    pub(super) fn finish(self, body: &[Stmt]) -> Result<IrFunction, RubyFrontendError> {
        self.finish_with_relocs(body).map(|(ir, _)| ir)
    }

    pub(super) fn finish_with_relocs(
        mut self,
        body: &[Stmt],
    ) -> Result<(IrFunction, Vec<IrRelocation>), RubyFrontendError> {
        let last = self.lower_stmts(body)?;
        self.b.mov(self.ret_val, last);
        self.b.jump(self.ret_label);

        if self.coro_enabled {
            let l_dispatch = self.coro_dispatch_label.expect("dispatch label missing");
            let frame = self.coro_frame.expect("coro frame vreg missing");
            self.b.bind_label(l_dispatch);

            for (slot_idx, lname) in self.coro_locals.iter().enumerate() {
                let idx_v = self
                    .b
                    .const_i64(RedValue::from_int((slot_idx + 1) as i64).0);
                let loaded = self.b.call_helper(ACTOR_HELPER_ARR_GET, frame, idx_v);
                let dst = self.locals[lname];
                self.b.mov(dst, loaded);
            }

            let rid_idx = self.b.const_i64(RedValue::from_int(0).0);
            let rid = self.b.call_helper(ACTOR_HELPER_ARR_GET, frame, rid_idx);
            for &(id, l_resume, _) in &self.coro_resume_points {
                let id_v = self.b.const_i64(RedValue::from_int(id).0);
                let l_next = self.b.new_label();
                self.b.branch_eq(rid, id_v, l_resume, l_next);
                self.b.bind_label(l_next);
            }
            self.b.mov(self.ret_val, self.nil);
            self.b.jump(self.ret_label);
        }

        self.b.bind_label(self.ret_label);
        self.b.ret(self.ret_val);
        let mut ir = self
            .b
            .build()
            .map_err(|e| RubyFrontendError::new(format!("IR build error: {e:?}")))?;
        if let (Some(l_fresh), Some(l_dispatch)) = (self.coro_fresh_label, self.coro_dispatch_label)
        {
            // Place the resume dispatcher right after entry and before l_fresh so every
            // dispatch -> l_resume jump is strictly forward (no spurious loop backedges).
            let fresh_pos = ir
                .insts
                .iter()
                .position(|i| *i == Inst::Label(l_fresh))
                .expect("fresh label missing");
            let disp_pos = ir
                .insts
                .iter()
                .position(|i| *i == Inst::Label(l_dispatch))
                .expect("dispatch label missing");
            let ret_pos = ir
                .insts
                .iter()
                .position(|i| *i == Inst::Label(self.ret_label))
                .expect("ret label missing");
            let dispatch_block: Vec<Inst> = ir.insts.drain(disp_pos..ret_pos).collect();
            let dispatch_len = dispatch_block.len() as u32;
            let shift_back = (disp_pos - fresh_pos) as u32;
            let fp = fresh_pos as u32;
            let dp = disp_pos as u32;
            let rp = ret_pos as u32;
            for r in &mut self.relocs {
                if r.inst_index >= fp && r.inst_index < dp {
                    r.inst_index += dispatch_len;
                } else if r.inst_index >= dp && r.inst_index < rp {
                    r.inst_index -= shift_back;
                }
            }
            ir.insts.splice(fresh_pos..fresh_pos, dispatch_block);
        }
        Ok((ir, self.relocs))
    }
}

pub(super) fn lower_function(
    layout: &SlotLayout,
    def: &FnDef,
    current_class: Option<&str>,
) -> Result<IrFunction, RubyFrontendError> {
    lower_function_with_relocs(layout, def, current_class).map(|(ir, _)| ir)
}

pub(super) fn lower_function_with_relocs(
    layout: &SlotLayout,
    def: &FnDef,
    current_class: Option<&str>,
) -> Result<(IrFunction, Vec<IrRelocation>), RubyFrontendError> {
    let mut lowerer = FnLowerer::new(layout, current_class.map(|s| s.to_string()));
    lowerer.in_class_method = is_class_method_name(&def.name);
    lowerer.current_fn_params = def.params.clone();
    lowerer.current_fn_kw_params = def.kw_params.clone();
    lowerer.current_super_target = def.super_target.clone();
    let is_coro = stmts_contain_receive(&def.body);
    if is_coro {
        let mut all_set = BTreeSet::new();
        if current_class.is_some() {
            all_set.insert("self".to_string());
        }
        for p in &def.params {
            all_set.insert(p.name.clone());
            if let Some(d) = &p.default {
                collect_all_locals_in_expr(d, &mut all_set);
            }
        }
        if let Some(rname) = &def.rest_param {
            all_set.insert(rname.clone());
        }
        for kp in &def.kw_params {
            all_set.insert(kp.name.clone());
            if let Some(d) = &kp.default {
                collect_all_locals_in_expr(d, &mut all_set);
            }
        }
        if let Some(krname) = &def.kw_rest_param {
            all_set.insert(krname.clone());
        }
        if let Some(bname) = &def.block_param {
            all_set.insert(bname.clone());
        }
        collect_all_locals_in_stmts(&def.body, &mut all_set);
        lowerer.begin_coroutine(all_set.into_iter().collect());
    }

    let fixed_offset = if current_class.is_some() {
        let self_v = lowerer.b.param(0);
        if lowerer.coro_enabled {
            let dst = lowerer.locals["self"];
            lowerer.b.mov(dst, self_v);
        } else {
            lowerer.locals.insert("self".to_string(), self_v);
        }
        1usize
    } else {
        0usize
    };

    let boxed_vars = match current_class {
        Some(cls) => layout
            .class_boxed
            .get(&(cls.to_string(), def.name.clone()))
            .cloned()
            .unwrap_or_default(),
        None => layout.fn_boxed.get(&def.name).cloned().unwrap_or_default(),
    };

    let all_param_specs: Vec<(&str, Option<&Expr>)> = def
        .params
        .iter()
        .map(|p| (p.name.as_str(), p.default.as_ref()))
        .chain(def.rest_param.as_deref().map(|r| (r, None)))
        .chain(
            def.kw_params
                .iter()
                .map(|kp| (kp.name.as_str(), kp.default.as_ref())),
        )
        .chain(def.kw_rest_param.as_deref().map(|kr| (kr, None)))
        .collect();

    let mut bound_params = Vec::with_capacity(all_param_specs.len());
    for (idx, (pname, _)) in all_param_specs.iter().enumerate() {
        let native_idx = idx + fixed_offset;
        let pv = if native_idx < 2 {
            lowerer.b.param(native_idx as u8)
        } else {
            lowerer
                .b
                .call_helper(ACTOR_HELPER_POP_ARG, lowerer.zero, lowerer.zero)
        };
        let slot_v = if lowerer.coro_enabled {
            let dst = lowerer.locals[*pname];
            lowerer.b.mov(dst, pv);
            dst
        } else {
            lowerer.locals.insert((*pname).to_string(), pv);
            pv
        };
        bound_params.push(slot_v);
    }

    if let Some(bname) = &def.block_param {
        let bv = lowerer
            .b
            .call_helper(ACTOR_HELPER_BLOCK_CURRENT, lowerer.zero, lowerer.zero);
        if lowerer.coro_enabled {
            let dst = lowerer.locals[bname];
            lowerer.b.mov(dst, bv);
        } else {
            lowerer.locals.insert(bname.clone(), bv);
        }
    }

    let undef_v = lowerer.b.const_i64(RED_UNDEF);
    for ((_, default_opt), pv) in all_param_specs.iter().zip(bound_params.iter()) {
        if let Some(def_expr) = *default_opt {
            let l_default = lowerer.b.new_label();
            let l_ok = lowerer.b.new_label();
            lowerer.b.branch_eq(*pv, undef_v, l_default, l_ok);
            lowerer.b.bind_label(l_default);
            let dv = lowerer.lower_expr(def_expr)?;
            lowerer.b.mov(*pv, dv);
            lowerer.b.jump(l_ok);
            lowerer.b.bind_label(l_ok);
        }
    }

    // Box captured params & captured locals after resolving parameter defaults
    for (pname, _) in &all_param_specs {
        if boxed_vars.contains(*pname) {
            let pv = lowerer.locals[*pname];
            lowerer.box_param(pname, pv);
        }
    }
    if let Some(bname) = &def.block_param {
        if boxed_vars.contains(bname) {
            let bv = lowerer.locals[bname];
            lowerer.box_param(bname, bv);
        }
    }
    lowerer.prebox_locals(&boxed_vars);
    if !lowerer.coro_enabled {
        lowerer.known_ints = compute_known_int_locals(
            &def.body,
            &def.params,
            &def.kw_params,
            def.block_param.as_deref(),
            &boxed_vars,
        );
    }

    lowerer.finish_with_relocs(&def.body)
}

pub(super) fn lower_closure_slot(
    layout: &SlotLayout,
    plan: &ClosurePlan,
) -> Result<IrFunction, RubyFrontendError> {
    lower_closure_slot_with_relocs(layout, plan).map(|(ir, _)| ir)
}

pub(super) fn lower_closure_slot_with_relocs(
    layout: &SlotLayout,
    plan: &ClosurePlan,
) -> Result<(IrFunction, Vec<IrRelocation>), RubyFrontendError> {
    let mut lowerer = FnLowerer::new(layout, plan.current_class.clone());
    lowerer.in_class_method = plan.in_class_method;
    lowerer.in_closure = true;
    let closure_val = lowerer.b.param(0);
    let argc_raw = lowerer.b.param(1);

    for (idx, cap_name) in plan.captures.iter().enumerate() {
        let idx_v = lowerer.b.const_i64(RedValue::from_int(idx as i64).0);
        let cap_v = lowerer
            .b
            .call_helper(ACTOR_HELPER_CLOSURE_ENV_GET, closure_val, idx_v);
        lowerer.locals.insert(cap_name.clone(), cap_v);
        if cap_name != "self" {
            lowerer.boxed_locals.insert(cap_name.clone());
        }
    }

    let undef_v = lowerer.b.const_i64(RED_UNDEF);
    let mut param_vregs = Vec::with_capacity(plan.params.len());
    for (k, _p) in plan.params.iter().enumerate() {
        let k_v = lowerer.b.const_i64(RedValue::from_int(k as i64).0);
        let arg_v = lowerer.b.new_vreg();
        let l_pop = lowerer.b.new_label();
        let l_miss = lowerer.b.new_label();
        let l_next = lowerer.b.new_label();
        lowerer.b.branch_lt(k_v, argc_raw, l_pop, l_miss);
        lowerer.b.bind_label(l_pop);
        let popped = lowerer
            .b
            .call_helper(ACTOR_HELPER_POP_ARG, lowerer.zero, lowerer.zero);
        lowerer.b.mov(arg_v, popped);
        lowerer.b.jump(l_next);
        lowerer.b.bind_label(l_miss);
        lowerer.b.mov(arg_v, undef_v);
        lowerer.b.jump(l_next);
        lowerer.b.bind_label(l_next);
        param_vregs.push(arg_v);
    }

    // Collect or drain any excess positional arguments passed to this closure.
    let n_params_v = lowerer
        .b
        .const_i64(RedValue::from_int(plan.params.len() as i64).0);
    let drain_i = lowerer.b.new_vreg();
    lowerer.b.mov(drain_i, n_params_v);
    let extra_arr = if plan.rest_param.is_some() || plan.kw_rest_param.is_some() {
        Some(
            lowerer
                .b
                .call_helper(ACTOR_HELPER_ARR_NEW, lowerer.zero, lowerer.zero),
        )
    } else {
        None
    };
    let l_dhead = lowerer.b.new_label();
    let l_dbody = lowerer.b.new_label();
    let l_ddone = lowerer.b.new_label();
    lowerer.b.bind_label(l_dhead);
    lowerer.b.branch_lt(drain_i, argc_raw, l_dbody, l_ddone);
    lowerer.b.bind_label(l_dbody);
    let popped = lowerer
        .b
        .call_helper(ACTOR_HELPER_POP_ARG, lowerer.zero, lowerer.zero);
    if let Some(arr) = extra_arr {
        let _ = lowerer.b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, popped);
    }
    let next_d = lowerer.b.add(drain_i, lowerer.two_raw);
    lowerer.b.mov(drain_i, next_d);
    lowerer.b.jump(l_dhead);
    lowerer.b.bind_label(l_ddone);

    if let Some(arr) = extra_arr {
        if let Some(krname) = &plan.kw_rest_param {
            let map_tag = lowerer
                .b
                .const_i64(RedValue::from_int(crate::value::RED_TYPE_MAP).0);
            let elen = lowerer.b.call_helper(ACTOR_HELPER_LEN, arr, lowerer.zero);
            let kw_v = lowerer.b.new_vreg();
            let rest_v = lowerer.b.new_vreg();
            let l_chk_last = lowerer.b.new_label();
            let l_empty = lowerer.b.new_label();
            let l_is_map = lowerer.b.new_label();
            let l_not_map = lowerer.b.new_label();
            let l_kdone = lowerer.b.new_label();
            lowerer.b.branch_lt(lowerer.one_raw, elen, l_chk_last, l_empty);
            lowerer.b.bind_label(l_chk_last);
            let last_idx = lowerer.b.sub(elen, lowerer.two_raw);
            let last_el = lowerer.b.call_helper(ACTOR_HELPER_ARR_GET, arr, last_idx);
            let last_t = lowerer
                .b
                .call_helper(ACTOR_HELPER_TYPE_OF, last_el, lowerer.zero);
            lowerer.b.branch_eq(last_t, map_tag, l_is_map, l_not_map);
            lowerer.b.bind_label(l_is_map);
            lowerer.b.mov(kw_v, last_el);
            let _ = lowerer
                .b
                .call_helper(ACTOR_HELPER_PUSH_ARG, last_idx, lowerer.zero);
            let sliced = lowerer
                .b
                .call_helper(ACTOR_HELPER_ARR_SLICE, arr, lowerer.one_raw);
            lowerer.b.mov(rest_v, sliced);
            lowerer.b.jump(l_kdone);
            lowerer.b.bind_label(l_not_map);
            let empty_m1 = lowerer
                .b
                .call_helper(ACTOR_HELPER_MAP_NEW, lowerer.zero, lowerer.zero);
            lowerer.b.mov(kw_v, empty_m1);
            lowerer.b.mov(rest_v, arr);
            lowerer.b.jump(l_kdone);
            lowerer.b.bind_label(l_empty);
            let empty_m2 = lowerer
                .b
                .call_helper(ACTOR_HELPER_MAP_NEW, lowerer.zero, lowerer.zero);
            lowerer.b.mov(kw_v, empty_m2);
            lowerer.b.mov(rest_v, arr);
            lowerer.b.jump(l_kdone);
            lowerer.b.bind_label(l_kdone);
            lowerer.locals.insert(krname.clone(), kw_v);
            if plan.boxed_vars.contains(krname) {
                lowerer.box_param(krname, kw_v);
            }
            if let Some(rname) = &plan.rest_param {
                lowerer.locals.insert(rname.clone(), rest_v);
                if plan.boxed_vars.contains(rname) {
                    lowerer.box_param(rname, rest_v);
                }
            }
        } else if let Some(rname) = &plan.rest_param {
            lowerer.locals.insert(rname.clone(), arr);
            if plan.boxed_vars.contains(rname) {
                lowerer.box_param(rname, arr);
            }
        }
    }

    for (p, pv) in plan.params.iter().zip(param_vregs.iter()) {
        let l_default = lowerer.b.new_label();
        let l_ok = lowerer.b.new_label();
        lowerer.b.branch_eq(*pv, undef_v, l_default, l_ok);
        lowerer.b.bind_label(l_default);
        if let Some(def_expr) = &p.default {
            let dv = lowerer.lower_expr(def_expr)?;
            lowerer.b.mov(*pv, dv);
        } else {
            lowerer.b.mov(*pv, lowerer.nil);
        }
        lowerer.b.jump(l_ok);
        lowerer.b.bind_label(l_ok);
        lowerer.locals.insert(p.name.clone(), *pv);
    }

    for p in &plan.params {
        if plan.boxed_vars.contains(&p.name) {
            let pv = lowerer.locals[&p.name];
            lowerer.box_param(&p.name, pv);
        }
    }
    lowerer.prebox_locals(&plan.boxed_vars);

    lowerer.finish_with_relocs(&plan.body)
}
